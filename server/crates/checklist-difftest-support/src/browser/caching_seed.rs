use crate::identity::{
    Fixture, Key, MACHINE_ID, PROJECT, grant_owner_project, machine_approval, native_binding,
};
use checklist_domain::identity::{BrokerBinding, Digest, Origin, Permission, encode_secret};
use checklist_store_identity::{
    Credentials,
    browser::{BrowserPairFinish, BrowserPairStart},
};
use checklist_store_runtime::identity::{BrowserApproval, BrowserPeer};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) async fn seed_project_and_ticket(f: &Fixture) {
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

pub(super) async fn enroll_agent(f: &Fixture) -> (String, Credentials) {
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

pub(super) async fn enroll_browser(f: &Fixture) -> (String, Credentials, String) {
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

pub(super) fn clone_credentials(c: &Credentials) -> Credentials {
    Credentials {
        issuer_id: c.issuer_id.clone(),
        issuer_generation: c.issuer_generation.clone(),
        audience: c.audience,
        access_token: c.access_token.clone(),
        refresh_token: c.refresh_token.clone(),
        expires_in: c.expires_in,
    }
}
