use crate::identity_fixture::{self, Key, native_binding, pair, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{
    Audience, BrokerBinding, EnrollmentPurpose, KeyPurpose, MachineApproval, Permission,
};
use checklist_store_identity::Credentials;
use checklist_store_native_service::desktop_observations::{DesktopProvider, Target};
use reqwest::{RequestBuilder, StatusCode, Url};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

pub(super) use crate::identity_fixture::{OTHER_PROJECT, OWNER_ID, PROJECT};
pub(super) const TASK: &str = "ticket-café";

pub(super) struct Fixture {
    pub identity: identity_fixture::Fixture,
    pub machine: Credentials,
    pub agents: Vec<Credentials>,
    machine_key: Key,
    binding: BrokerBinding,
    client: reqwest::Client,
    url: Url,
    server: JoinHandle<()>,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let identity = identity_fixture::Fixture::new().await;
        identity.store.prepare_event_window().await.unwrap();
        let mut approval = identity_fixture::machine_approval(Permission::Write);
        let capabilities = &mut approval.workspaces[0].capabilities;
        capabilities.extend(["message_send", "session_inbox", "message_ack"].map(str::to_owned));
        let machine_key = Key::new();
        let machine = install(&identity, "machine-fixture", &machine_key, &approval).await;
        let mut binding = native_binding();
        binding.conversation = "synthetic-main".into();
        binding
            .capabilities
            .clone_from(&approval.workspaces[0].capabilities);
        let mut peer = binding.clone();
        peer.conversation = "synthetic-peer".into();
        let agents = vec![
            identity.agent(&machine_key, &machine, &binding).await,
            identity.agent(&machine_key, &machine, &peer).await,
        ];
        for project in [PROJECT, OTHER_PROJECT] {
            seed_owner_agent_project(&identity.pool, project).await;
        }
        let routes =
            checklist_api::agents::router(identity.service.clone(), [18; 32], reply, reserve);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        Self {
            identity,
            machine,
            agents,
            machine_key,
            binding,
            client,
            url,
            server,
        }
    }

    pub(super) fn session(&self) -> &str {
        &self.agents[0].issuer_id
    }

    pub(super) async fn reenroll(&self) -> Credentials {
        self.identity
            .agent(&self.machine_key, &self.machine, &self.binding)
            .await
    }

    pub(super) fn owner(&self, route: &[&str], query: &[(&str, &str)]) -> RequestBuilder {
        self.get(&self.identity.owner.access_token, route, query)
    }

    pub(super) fn get(
        &self,
        token: &str,
        route: &[&str],
        query: &[(&str, &str)],
    ) -> RequestBuilder {
        let mut url = self.url.clone();
        url.path_segments_mut().unwrap().clear().extend(route);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        self.client.get(url).bearer_auth(token)
    }

    pub(super) async fn unlinked_machine(&self) {
        let mut approval = identity_fixture::machine_approval(Permission::Read);
        approval.workspaces.clear();
        install(&self.identity, "unlinked", &Key::new(), &approval).await;
    }

    pub(super) async fn retained_session(&self) {
        sqlx::query("INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state,ended_at)
                     VALUES('retained',1,'claude',1,'ended',clock_timestamp())")
            .execute(&self.identity.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
                     VALUES($1,'retained',1,'fenced',0)")
            .bind(PROJECT).execute(&self.identity.pool).await.unwrap();
    }

    pub(super) async fn claude_desktop(&self) -> (Credentials, Credentials, Target) {
        let mut binding = self.binding.clone();
        binding.provider = "claude".into();
        binding.binding_scope = "claude_desktop".into();
        binding.workspace_id = "synthetic-desktop-root".into();
        let conversation = uuid::Uuid::new_v4();
        binding.conversation = conversation.to_string();
        let mut approval = identity_fixture::machine_approval(Permission::Write);
        approval.providers = [binding.provider.clone()].into();
        let workspace = &mut approval.workspaces[0];
        workspace.id.clone_from(&binding.workspace_id);
        workspace.binding_scope.clone_from(&binding.binding_scope);
        workspace.capabilities.clone_from(&binding.capabilities);
        let key = Key::new();
        let machine = install(&self.identity, "synthetic-claude-desktop", &key, &approval).await;
        let agent = self.identity.agent(&key, &machine, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id.clone(),
            recipient_generation: 1,
            installation: binding.native_installation,
            conversation,
            provider: DesktopProvider::Claude,
        };
        (machine, agent, target)
    }

    pub(super) async fn message(
        &self,
        project: &str,
        id: &str,
        (task, kind): (Option<&str>, &str),
        body: &str,
        details: Value,
    ) {
        sqlx::query("INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
                     effective_audience,body,created_at,pickup_pending,details)
                     VALUES($1,$2,1,$3,'system','system','system',$4,'all',$5,'2026-12-02T01:00:00Z',$2='general',$6)")
            .bind(project).bind(id).bind(task).bind(kind).bind(body).bind(details)
            .execute(&self.identity.pool).await.unwrap();
    }

    pub(super) async fn delivery(
        &self,
        project: &str,
        message: &str,
        id: &str,
        (recipient, generation): (&str, i64),
        state: &str,
    ) {
        sqlx::query("INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
                     recipient_generation,state,push_state,external_outcome,created_at,acknowledged_at)
                     VALUES($1,$2,1,$3,$4,$5,CASE $6 WHEN 'relayed' THEN 'queued' ELSE $6 END,
                        CASE $6 WHEN 'relayed' THEN 'provider_accepted' END, CASE $6 WHEN 'relayed' THEN 'delivered'
                        WHEN 'acknowledged' THEN 'acknowledged' ELSE 'never_dispatched' END,
                        clock_timestamp(),CASE WHEN $6='acknowledged' THEN clock_timestamp() END)")
            .bind(project).bind(id).bind(message).bind(recipient).bind(generation).bind(state)
            .execute(&self.identity.pool).await.unwrap();
    }

    pub(super) async fn status(&self, status: &str) {
        sqlx::query("UPDATE checklist.tickets SET status_id=$3,revision=revision+1 WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(TASK).bind(status).execute(&self.identity.pool).await.unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn install(
    f: &identity_fixture::Fixture,
    id: &str,
    key: &Key,
    approval: &MachineApproval,
) -> Credentials {
    let target = key.target(id, KeyPurpose::MachineAttestation);
    let purpose = EnrollmentPurpose::MachineEnroll;
    let args = json!({"purpose":purpose,"target":target,"machine":approval});
    let signed = sign_command(f, "POST /v1/auth/machines/enrollments", None, &args).await;
    let approved = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            Some(approval.clone()),
            purpose,
        )
        .await
        .unwrap()
        .1
        .unwrap();
    pair(&f.service, Audience::Machine, &approved, key).await
}

pub(super) async fn data(response: reqwest::Response) -> Value {
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let mut response: Value = serde_json::from_slice(&bytes).unwrap();
    response.get_mut("data").unwrap().take()
}

pub(super) async fn error(response: reqwest::Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = response.bytes().await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], code);
}

async fn seed_owner_agent_project(pool: &sqlx::PgPool, project: &str) {
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'epic','ID-E1',1,'Synthetic')",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,s,1,s,s,ord FROM unnest(ARRAY['active','done','canceled']) WITH ORDINALITY t(s,ord)",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(project)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES($1,$2,'ID-1',1,'epic','active','Synthetic','ready')",
    )
    .bind(project)
    .bind(TASK)
    .execute(pool)
    .await
    .unwrap();
}

fn reply(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}

fn reserve(_: &Extensions, size: usize) -> Option<OwnedSemaphorePermit> {
    Arc::new(Semaphore::new(16 * 1024 * 1024))
        .try_acquire_many_owned(size.try_into().ok()?)
        .ok()
}
