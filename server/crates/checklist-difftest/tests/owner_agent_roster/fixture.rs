use crate::suite_owner_agent_roster::identity_fixture::{self, Key, OWNER_ID, PROJECT};
use axum::{Json, response::IntoResponse};
use checklist_domain::identity::{BrokerBinding, MachineHost, MachinePlatform, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(super) const ROSTER: [&str; 3] = ["v1", "agents", "roster"];
pub(super) const PRIMARY_HOST: &str = "10000000-0000-4000-8000-000000000002";
pub(super) const SECONDARY_HOST: &str = "10000000-0000-4000-8000-000000000001";
pub(super) const HOST_NAME: &str = "Studio Desk";

pub(super) struct Fixture {
    pub identity: identity_fixture::Fixture,
    pub primary: Credentials,
    pub sessions: BTreeMap<&'static str, Credentials>,
    client: Client,
    base: Url,
    server: JoinHandle<()>,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let identity = identity_fixture::Fixture::new().await;
        identity.store.prepare_event_window().await.unwrap();
        let (primary, sessions) = enroll(&identity).await;
        seed(&identity, &sessions).await;
        let app = checklist_api::agents::router(
            identity.service.clone(),
            [23; 32],
            |_, value| Json(value).into_response(),
            |_, _| None,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        Self {
            identity,
            primary,
            sessions,
            client,
            base,
            server,
        }
    }

    pub(super) fn id(&self, name: &str) -> &str {
        &self.sessions[name].issuer_id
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
        let mut url = self.base.clone();
        url.path_segments_mut().unwrap().clear().extend(route);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.client.get(url).bearer_auth(token)
    }

    pub(super) async fn check_unchanged(&self) {
        let rows: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT id::text,revision::bigint,state FROM checklist.sessions WHERE id=ANY($1::text[]) ORDER BY id COLLATE \"C\"",
        )
        .bind([self.id("quiet"), self.id("working")].as_slice())
        .fetch_all(&self.identity.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|(_, revision, state)| *revision == 1 && state == "active")
        );
        let claim: (i64, String, bool) = sqlx::query_as(
            "SELECT revision::bigint,state,ended_at IS NULL FROM checklist.attempts WHERE project_id=$1 AND id='claim-implementation'",
        )
        .bind(PROJECT)
        .fetch_one(&self.identity.pool)
        .await
        .unwrap();
        assert_eq!(claim, (1, "active".to_owned(), true));
    }

    pub(super) async fn rename_work(&self) {
        sqlx::query("UPDATE checklist.tickets SET title='Edited work',revision=revision+1 WHERE project_id=$1 AND id='review'")
            .bind(PROJECT).execute(&self.identity.pool).await.unwrap();
    }

    pub(super) async fn rename_primary_host(&self, name: &str) {
        sqlx::query("UPDATE checklist.roster_physical_hosts SET name=$1 WHERE computer_id=$2")
            .bind(name)
            .bind(Uuid::parse_str(PRIMARY_HOST).unwrap())
            .execute(&self.identity.pool)
            .await
            .unwrap();
    }

    pub(super) async fn enrolled_hosts(&self) -> Value {
        sqlx::query_scalar(
            "SELECT jsonb_build_array(
                (SELECT jsonb_agg(to_jsonb(m) ORDER BY issuer_id) FROM checklist.identity_machines m),
                (SELECT jsonb_agg(to_jsonb(h) ORDER BY computer_id) FROM checklist.roster_physical_hosts h)
            )",
        )
        .fetch_one(&self.identity.pool)
        .await
        .unwrap()
    }

    pub(super) async fn enroll_same_workspace_legacy_agent(&self) -> String {
        let template = identity_fixture::native_binding();
        let session =
            enroll_host_agent(&self.identity, &template, "roster-legacy-other", None).await;
        let same_workspace: bool = sqlx::query_scalar(
            "SELECT count(DISTINCT s.machine_id)=2
                AND count(DISTINCT s.provider)=1
                AND count(DISTINCT b.attestation->>'root_fingerprint')=1
             FROM checklist.sessions s JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
             WHERE s.id=ANY($1::text[])",
        )
        .bind([self.id("legacy"), session.issuer_id.as_str()].as_slice())
        .fetch_one(&self.identity.pool)
        .await
        .unwrap();
        assert!(same_workspace);
        session.issuer_id
    }

    pub(super) async fn revoke_coverage(&self, project: &str) {
        sqlx::query("UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
            .bind(project).bind(OWNER_ID).execute(&self.identity.pool).await.unwrap();
    }

    pub(super) async fn seed_more_projects(&self, large: bool) {
        let mut tx = self.identity.pool.begin().await.unwrap();
        sqlx::query(include_str!("page_projects.sql"))
            .bind(large)
            .bind(OWNER_ID)
            .execute(&mut *tx)
            .await
            .unwrap();
        if large {
            sqlx::raw_sql(include_str!("page_agents.sql"))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn enroll(
    identity: &identity_fixture::Fixture,
) -> (Credentials, BTreeMap<&'static str, Credentials>) {
    let key = Key::new();
    let mut binding = identity_fixture::native_binding();
    let mut approval = identity_fixture::machine_approval(Permission::Write);
    approval.host = Some(host(PRIMARY_HOST, MachinePlatform::Linux));
    binding
        .capabilities
        .clone_from(&approval.workspaces[0].capabilities);
    let primary = identity
        .enroll_approved_machine(identity_fixture::MACHINE_ID, &key, approval)
        .await;
    let mut sessions = BTreeMap::new();
    for name in [
        "working",
        "orchestrator",
        "recent-a",
        "recent-z",
        "quiet",
        "ended",
        "revoked",
        "closed",
    ] {
        binding.conversation = format!("roster-{name}");
        sessions.insert(name, identity.agent(&key, &primary, &binding).await);
    }

    for (name, host) in [
        (
            "secondary",
            Some(host(SECONDARY_HOST, MachinePlatform::Macos)),
        ),
        ("cohost", Some(host(PRIMARY_HOST, MachinePlatform::Linux))),
        ("legacy", None),
    ] {
        let issuer = format!("roster-{name}");
        sessions.insert(
            name,
            enroll_host_agent(identity, &binding, &issuer, host).await,
        );
    }
    let mut approval = identity_fixture::machine_approval(Permission::Read);
    approval.workspaces.clear();
    identity
        .enroll_approved_machine("roster-empty", &Key::new(), approval)
        .await;
    (primary, sessions)
}

fn host(computer_id: &str, platform: MachinePlatform) -> MachineHost {
    MachineHost {
        computer_id: Uuid::parse_str(computer_id).unwrap(),
        name: HOST_NAME.to_owned(),
        platform,
    }
}

async fn enroll_host_agent(
    identity: &identity_fixture::Fixture,
    template: &BrokerBinding,
    issuer: &str,
    host: Option<MachineHost>,
) -> Credentials {
    let key = Key::new();
    let mut binding = template.clone();
    binding.conversation = format!("{issuer}-conversation");
    binding.workspace_id = format!("{issuer}-root");
    let mut approval = identity_fixture::machine_approval(Permission::Write);
    approval.host = host;
    approval.workspaces[0].id.clone_from(&binding.workspace_id);
    binding
        .capabilities
        .clone_from(&approval.workspaces[0].capabilities);
    let machine = identity
        .enroll_approved_machine(issuer, &key, approval)
        .await;
    identity.agent(&key, &machine, &binding).await
}

async fn seed(identity: &identity_fixture::Fixture, sessions: &BTreeMap<&str, Credentials>) {
    let entries = Value::Array(
        sessions
            .iter()
            .map(|(name, credentials)| json!({"name":name,"id":credentials.issuer_id}))
            .collect(),
    );
    let mut tx = identity.pool.begin().await.unwrap();
    sqlx::query("CREATE TEMP TABLE roster_fixture_sessions(name text PRIMARY KEY, id text NOT NULL) ON COMMIT DROP")
        .execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO roster_fixture_sessions SELECT name,id FROM jsonb_to_recordset($1) AS e(name text,id text)")
        .bind(entries).execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(include_str!("records.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    identity_fixture::grant_owner_project(&identity.pool, "quiet-project").await;
}
