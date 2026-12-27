//! Minimal PostgreSQL wire statement counter for O(1) statement-count proofs (CL-921).

use crate::fixtures::{
    Fixture, create_disposable_database, disposable_endpoint, grant_owner_project,
};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_runtime::Store;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;

pub(crate) struct Measured {
    pub(crate) f: Fixture,
    counts: Arc<AtomicUsize>,
    accept_task: JoinHandle<()>,
}

impl Drop for Measured {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl Measured {
    pub(crate) async fn new() -> Self {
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

        let (port, counts, accept_task) = start_proxy(&endpoint).await;
        let opts = endpoint
            .clone()
            .database(&db)
            .host("127.0.0.1")
            .port(port)
            .ssl_mode(PgSslMode::Disable);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        let f = Fixture::with_owner(pool, identity, Arc::new(AtomicUsize::new(0))).await;
        f.store.prepare_event_window().await.unwrap();
        for project in ["project-identity", "other-project"] {
            sqlx::query(
                "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                   policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                   next_ticket_number,next_epic_number,next_triage_number)
                 VALUES ($1,1,$1,'ID','allowed',1,1,1,1,30,10,2,2)",
            )
            .bind(project)
            .execute(&f.pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)")
                .bind(project)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        grant_owner_project(&f.pool, "project-identity").await;
        Self {
            f,
            counts,
            accept_task,
        }
    }

    pub(crate) fn reset(&self) {
        self.counts.store(0, Ordering::SeqCst);
    }

    pub(crate) fn statements(&self) -> usize {
        self.counts.load(Ordering::SeqCst)
    }
}

async fn start_proxy(base: &PgConnectOptions) -> (u16, Arc<AtomicUsize>, JoinHandle<()>) {
    let upstream = (base.get_host().to_owned(), base.get_port());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let counts = Arc::new(AtomicUsize::new(0));
    let shared = counts.clone();
    let task = tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(connect_and_proxy(client, upstream.clone(), shared.clone()));
        }
    });
    (port, counts, task)
}

async fn connect_and_proxy(client: TcpStream, target: (String, u16), counts: Arc<AtomicUsize>) {
    let Ok(server) = TcpStream::connect((target.0.as_str(), target.1)).await else {
        return;
    };
    let _ = client.set_nodelay(true);
    let _ = server.set_nodelay(true);
    proxy_conn(client, server, counts).await;
}

async fn proxy_conn(client: TcpStream, server: TcpStream, counts: Arc<AtomicUsize>) {
    let (mut c_rx, mut c_tx) = client.into_split();
    let (mut s_rx, mut s_tx) = server.into_split();
    let back = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut s_rx, &mut c_tx).await;
    });
    let _ = forward_client(&mut c_rx, &mut s_tx, &counts).await;
    let _ = s_tx.shutdown().await;
    back.abort();
}

async fn forward_client(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
    counts: &AtomicUsize,
) -> std::io::Result<()> {
    if copy_startup(rx, tx).await? {
        let _ = copy_startup(rx, tx).await?;
    }
    let mut head = [0u8; 5];
    while rx.read_exact(&mut head).await.is_ok() {
        let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if size < 4 {
            break;
        }
        let mut body = vec![0u8; size - 4];
        rx.read_exact(&mut body).await?;
        if matches!(head[0], b'Q' | b'E') {
            counts.fetch_add(1, Ordering::SeqCst);
        }
        tx.write_all(&head).await?;
        tx.write_all(&body).await?;
    }
    Ok(())
}

async fn copy_startup(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<bool> {
    let mut len = [0u8; 4];
    rx.read_exact(&mut len).await?;
    let total = u32::from_be_bytes(len) as usize;
    if total < 4 {
        return Ok(false);
    }
    let mut payload = vec![0u8; total - 4];
    rx.read_exact(&mut payload).await?;
    tx.write_all(&len).await?;
    tx.write_all(&payload).await?;
    Ok(total == 8 && payload == 80_877_103u32.to_be_bytes())
}
