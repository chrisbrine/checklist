//! Disposable PostgreSQL 19 fixture and wire-level protocol counter for CL-694 tests.

use super::fixtures::{
    Fixture, Key, MACHINE_ID, PROJECT, create_disposable_database, disposable_endpoint,
    grant_owner_project, machine_approval, native_binding,
};
use checklist_domain::identity::{BrokerBinding, Digest, Origin, Permission, encode_secret};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::{
    Credentials,
    browser::{BrowserPairFinish, BrowserPairStart},
};
use checklist_store_runtime::{
    Store,
    identity::{BrowserApproval, BrowserPeer, BrowserRequest},
};
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;
use wire_trace::ConnStatements;

#[path = "wire_trace.rs"]
mod wire_trace;

#[derive(Default)]
pub(super) struct WireCounts {
    simple: AtomicUsize,
    execute: AtomicUsize,
    sync: AtomicUsize,
    executed: Mutex<Vec<String>>,
}

impl WireCounts {
    pub(super) fn reset(&self) {
        self.simple.store(0, Ordering::SeqCst);
        self.execute.store(0, Ordering::SeqCst);
        self.sync.store(0, Ordering::SeqCst);
        self.executed.lock().unwrap().clear();
    }

    /// The SQL text of every statement counted since the last reset, in wire order.
    pub(super) fn executed(&self) -> Vec<String> {
        self.executed.lock().unwrap().clone()
    }

    pub(super) fn snapshot(&self) -> (usize, usize, usize) {
        (
            self.simple.load(Ordering::SeqCst),
            self.execute.load(Ordering::SeqCst),
            self.sync.load(Ordering::SeqCst),
        )
    }

    pub(super) fn statements(&self) -> usize {
        self.simple.load(Ordering::SeqCst) + self.execute.load(Ordering::SeqCst)
    }

    pub(super) fn round_trips(&self) -> usize {
        self.simple.load(Ordering::SeqCst) + self.sync.load(Ordering::SeqCst)
    }
}

pub(super) struct WireProxy {
    port: u16,
    pub(super) counts: Arc<WireCounts>,
    accept_task: JoinHandle<()>,
}

impl Drop for WireProxy {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl WireProxy {
    async fn start(base: &PgConnectOptions) -> Self {
        let upstream = (base.get_host().to_owned(), base.get_port());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let counts = Arc::new(WireCounts::default());
        let accept_task = tokio::spawn(accept_proxy_loop(listener, upstream, counts.clone()));
        Self {
            port,
            counts,
            accept_task,
        }
    }

    fn connect_options(&self, base: &PgConnectOptions, db: &str) -> PgConnectOptions {
        base.clone()
            .database(db)
            .host("127.0.0.1")
            .port(self.port)
            .ssl_mode(PgSslMode::Disable)
    }
}

async fn accept_proxy_loop(
    listener: TcpListener,
    upstream: (String, u16),
    shared: Arc<WireCounts>,
) {
    while let Ok((client, _)) = listener.accept().await {
        tokio::spawn(connect_and_proxy(client, upstream.clone(), shared.clone()));
    }
}

async fn connect_and_proxy(client: TcpStream, target: (String, u16), metrics: Arc<WireCounts>) {
    if let Ok(server) = TcpStream::connect((target.0.as_str(), target.1)).await {
        // Parse, Bind and Execute travel as small writes. Avoid a delayed ACK
        // between frames when this proxy is used for latency measurements.
        client.set_nodelay(true).unwrap();
        server.set_nodelay(true).unwrap();
        proxy_conn(client, server, metrics).await;
    }
}

async fn proxy_conn(client: TcpStream, server: TcpStream, counts: Arc<WireCounts>) {
    let (mut c_rx, mut c_tx) = client.into_split();
    let (mut s_rx, mut s_tx) = server.into_split();
    let back = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut s_rx, &mut c_tx).await;
    });
    let _ = forward_pg_client(&mut c_rx, &mut s_tx, &counts).await;
    let _ = s_tx.shutdown().await;
    back.abort();
}

async fn forward_pg_client(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
    counts: &WireCounts,
) -> std::io::Result<()> {
    if copy_startup_msg(rx, tx).await? {
        let _ = copy_startup_msg(rx, tx).await?;
    }
    let mut head = [0u8; 5];
    let mut statements = ConnStatements::default();
    while rx.read_exact(&mut head).await.is_ok() {
        let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if size < 4 {
            break;
        }
        let mut body = vec![0u8; size - 4];
        rx.read_exact(&mut body).await?;
        record_pg_frame(head[0], counts);
        if let Some(sql) = statements.observe(head[0], &body) {
            counts.executed.lock().unwrap().push(sql);
        }
        tx.write_all(&head).await?;
        tx.write_all(&body).await?;
    }
    Ok(())
}

fn record_pg_frame(tag: u8, counts: &WireCounts) {
    match tag {
        b'Q' => {
            counts.simple.fetch_add(1, Ordering::SeqCst);
        }
        b'E' => {
            counts.execute.fetch_add(1, Ordering::SeqCst);
        }
        b'S' => {
            counts.sync.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
}

async fn copy_startup_msg(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<bool> {
    let mut len_bytes = [0u8; 4];
    rx.read_exact(&mut len_bytes).await?;
    let total = u32::from_be_bytes(len_bytes) as usize;
    if total < 4 {
        return Ok(false);
    }
    let mut payload = vec![0u8; total - 4];
    rx.read_exact(&mut payload).await?;
    tx.write_all(&len_bytes).await?;
    tx.write_all(&payload).await?;
    Ok(total == 8 && payload == 80_877_103u32.to_be_bytes())
}

pub(super) struct MeasuredFixture {
    pub(super) f: Fixture,
    pub(super) proxy: WireProxy,
    pub(super) machine_issuer: String,
    pub(super) agent: Credentials,
    pub(super) browser_issuer: String,
    pub(super) browser: Credentials,
    pub(super) browser_session: String,
    pub(super) ticket_id: String,
}

impl MeasuredFixture {
    pub(super) async fn new() -> Self {
        Self::with_connections(1).await
    }

    pub(super) async fn with_connections(max_connections: u32) -> Self {
        let endpoint = disposable_endpoint();
        let db = create_disposable_database(&endpoint).await;
        let setup_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(endpoint.clone().database(&db))
            .await
            .unwrap();
        Store::migrate(&setup_pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&setup_pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        setup_pool.close().await;

        let proxy = WireProxy::start(&endpoint).await;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(proxy.connect_options(&endpoint, &db))
            .await
            .unwrap();
        let f = Fixture::with_owner(pool, identity, Arc::new(AtomicUsize::new(0))).await;
        f.store.prepare_event_window().await.unwrap();
        seed_project_and_ticket(&f).await;
        let (machine_issuer, agent) = enroll_agent(&f).await;
        let (browser_issuer, browser, browser_session) = enroll_browser(&f).await;
        Self {
            f,
            proxy,
            machine_issuer,
            agent,
            browser_issuer,
            browser,
            browser_session,
            ticket_id: "ticket-cache-1".into(),
        }
    }

    pub(super) fn browser_request(&self) -> BrowserRequest {
        BrowserRequest {
            access: self.browser.access_token.clone(),
            login: "cache-reader".into(),
            origin: "https://checklist-web.nalgrove.home.arpa:8444".into(),
            session: self.browser_session.clone(),
        }
    }
}

async fn seed_project_and_ticket(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,
           policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
           next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,'Cache Project','CA','allowed',1,1,1,1,30,2,1,1)",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,color,sort_order,retired)
         VALUES ($1,'status-queued',1,'Queued','queued','gray',1,false),
                ($1,'status-active',1,'In progress','active','blue',2,false)",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics (project_id,id,key,revision,name)
         VALUES ($1,'epic-cache-1','CA-E1',1,'Cache Epic')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,title,brief,status_id,kind,priority,readiness,
           archived,trashed,purged,details,created_at,updated_at)
         VALUES ($1,'ticket-cache-1','CA-1',1,'epic-cache-1','Cache ticket','hello','status-queued','work','normal','ready',
           false,false,false,'{}',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    grant_owner_project(&f.pool, PROJECT).await;
}

fn default_agent_caps() -> BTreeSet<String> {
    [
        "project_list",
        "project_resolve",
        "policy_get",
        "taxonomy_get",
        "status_create",
        "task_get",
        "task_list",
        "task_context",
        "task_edit",
        "work_claim",
        "work_checkpoint",
        "history_list",
        "session_inbox",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

async fn enroll_agent(f: &Fixture) -> (String, Credentials) {
    let caps = default_agent_caps();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = caps.clone();
    let key = Key::new();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let binding = BrokerBinding {
        capabilities: caps,
        ..native_binding()
    };
    let agent = f.agent(&key, &machine, &binding).await;
    (machine.issuer_id, agent)
}

fn browser_approval(issuer: &str, origin: &str, fingerprint: Digest) -> BrowserApproval {
    serde_json::from_value(json!({
        "issuer_id": issuer,
        "login": "cache-reader",
        "web_origin": origin,
        "fingerprint": fingerprint,
        "projects": [{
            "project_id": PROJECT,
            "capabilities": [
                "projects_read",
                "tickets_read",
                "epics_read",
                "events_read",
                "ticket_detail_read"
            ]
        }],
        "reason": "cl-694 caching fixture"
    }))
    .unwrap()
}

async fn enroll_browser(f: &Fixture) -> (String, Credentials, String) {
    let issuer = Uuid::new_v4().to_string();
    let key = Key::new();
    let session = encode_secret(&[9; 16]);
    let origin = "https://checklist-web.nalgrove.home.arpa:8444";
    let approval = browser_approval(&issuer, origin, key.public().fingerprint());
    let approved = f
        .service
        .approve_browser_reader(&f.operator, approval, &Origin::parse(origin).unwrap())
        .await
        .unwrap();
    let peer = BrowserPeer {
        login: "cache-reader",
        origin,
        session: &session,
    };
    let start = f
        .service
        .credentials()
        .browser_pair_challenge(
            BrowserPairStart {
                issuer_id: issuer.clone(),
                approval_id: approved.approval_id,
                code: approved.code.clone(),
                public_key: key.public(),
            },
            peer.clone(),
        )
        .await
        .unwrap();
    let mut env = start.envelope;
    env.command_id = Uuid::new_v4();
    let finish = BrowserPairFinish {
        issuer_id: issuer.clone(),
        approval_id: approved.approval_id,
        code: approved.code,
        challenge_id: env.challenge_id,
        command_id: env.command_id,
        public_key: key.public(),
        signature: key.sign(&env),
    };
    let creds = f
        .service
        .credentials()
        .browser_pair_finish(finish, peer)
        .await
        .unwrap();
    (issuer, creds, session)
}
