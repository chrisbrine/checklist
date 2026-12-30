use super::{
    board::{PROJECT_BRIEF_TARGET, WORKFLOW_ATTACHMENT_TEXT, WORKFLOW_REVIEW_BODY},
    client::AgentClient,
    seed_tickets::{self, SeedActors, SeededTickets},
    server::HarnessServer,
};
use crate::identity_fixture::{Fixture, Key, MACHINE_ID, sign_command};
use checklist_api_registry::registry::catalog_capabilities;
use checklist_domain::identity::{
    BrokerBinding, Digest, MachineApproval, Permission, WorkspaceApproval,
};
use checklist_store_core::Identity;
use checklist_store_identity::Credentials;
use checklist_store_runtime::Store;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool, postgres::PgConnectOptions};
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

pub(super) struct EnrolledSessions {
    pub(super) machine_pkcs8: Vec<u8>,
    pub(super) machine: Credentials,
    pub(super) coord: Credentials,
    pub(super) worker: Credentials,
    pub(super) reviewer: Credentials,
    pub(super) worker_binding: BrokerBinding,
}

pub(super) async fn create_empty_db(endpoint: &PgConnectOptions, prefix: &str) -> (String, String) {
    let mut control = PgConnection::connect_with(endpoint)
        .await
        .expect("connect disposable PG");
    let num: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&mut control)
        .await
        .expect("PG version num");
    assert!((190000..200000).contains(&num.parse::<u32>().expect("numeric PG version")));
    let version_full: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut control)
        .await
        .expect("PG version string");
    let pg_version = version_full
        .split_whitespace()
        .next()
        .unwrap_or("19")
        .to_owned();
    let db_name = format!("{prefix}_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&mut control)
        .await
        .expect("create template DB");
    (db_name, pg_version)
}

pub(super) async fn create_project(fixture: &Fixture, name: &str, prefix: &str) -> String {
    let args = json!({"name": name, "key_prefix": prefix});
    let signed = sign_command(fixture, "project_create", None, &args).await;
    fixture
        .service
        .write_project_resource(
            &fixture.owner.access_token,
            "project_create",
            None,
            &args,
            signed.mutation(),
        )
        .await
        .expect("owner project_create");
    sqlx::query_scalar("SELECT id FROM checklist.projects WHERE key_prefix = $1")
        .bind(prefix)
        .fetch_one(&fixture.pool)
        .await
        .expect("lookup created project id")
}

pub(super) async fn normalize_five_statuses(pool: &PgPool, project_id: &str) -> String {
    sqlx::query(
        "DELETE FROM checklist.statuses
         WHERE project_id = $1 AND category IN ('parked', 'canceled')",
    )
    .bind(project_id)
    .execute(pool)
    .await
    .expect("keep 5 baseline statuses");
    sqlx::query(
        "UPDATE checklist.statuses SET name = 'Active'
         WHERE project_id = $1 AND category = 'active'",
    )
    .bind(project_id)
    .execute(pool)
    .await
    .expect("rename active status");
    sqlx::query_scalar(
        "SELECT id FROM checklist.statuses WHERE project_id = $1 AND category = 'blocked'",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .expect("blocked status id")
}

pub(super) async fn enroll_machine_and_sessions(
    fixture: &Fixture,
    project_id: &str,
) -> EnrolledSessions {
    let worker_caps = caps_for(&["worker"]);
    let coord_caps = caps_for(&["worker", "orchestrator"]);
    let reviewer_caps = caps_for(&["reviewer"]);
    let all_caps: BTreeSet<String> = worker_caps
        .iter()
        .chain(coord_caps.iter())
        .chain(reviewer_caps.iter())
        .cloned()
        .collect();

    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .expect("machine key")
            .as_ref()
            .to_vec();
    let key = Key::from_pkcs8(&pkcs8);
    let approval = MachineApproval {
        providers: ["codex".to_owned()].into(),
        workspaces: vec![WorkspaceApproval {
            id: "effort-ws-syn".to_owned(),
            project_id: project_id.to_owned(),
            root_ref: "effort-root-syn".to_owned(),
            root_fingerprint: Digest::hash(b"effort-root-syn"),
            binding_scope: "codex_container".to_owned(),
            permission: Permission::Write,
            capabilities: all_caps,
        }],
        host: None,
        all_projects: true,
    };
    let machine = fixture
        .enroll_approved_machine(MACHINE_ID, &key, approval)
        .await;
    let coord_binding = session_binding(&["worker", "orchestrator"], coord_caps);
    let worker_binding = session_binding(&["worker"], worker_caps);
    let reviewer_binding = session_binding(&["reviewer"], reviewer_caps);

    let coord = fixture.agent(&key, &machine, &coord_binding).await;
    let worker = fixture.agent(&key, &machine, &worker_binding).await;
    let reviewer = fixture.agent(&key, &machine, &reviewer_binding).await;
    label_sessions(&fixture.pool, &coord, &worker, &reviewer).await;

    EnrolledSessions {
        machine_pkcs8: pkcs8,
        machine,
        coord,
        worker,
        reviewer,
        worker_binding,
    }
}

pub(super) async fn populate_board(
    (pool, store, identity): (&PgPool, Arc<Store>, Identity),
    (project_id, blocked_status_id): (&str, &str),
    enrolled: &EnrolledSessions,
) -> (usize, [String; 3], SeededTickets) {
    let harness = HarnessServer::start(pool.clone(), store, identity).await;
    let mut coord = harness.agent_creds("coordinator", &enrolled.coord);
    let mut worker = harness.agent_creds("worker", &enrolled.worker);
    let mut reviewer = harness.agent_creds("reviewer", &enrolled.reviewer);
    coord.prime_catalog_unmeasured().await;
    worker.prime_catalog_unmeasured().await;
    reviewer.prime_catalog_unmeasured().await;

    let project_brief_bytes = configure_project_context(&mut coord, project_id).await;
    let tags = create_six_tags(&mut coord, project_id).await;
    let epics = create_three_epics(&mut coord, project_id).await;
    let mut actors = SeedActors {
        project_id,
        blocked_status_id,
        epics: &epics,
        tags: &tags,
        coord: &mut coord,
        worker: &mut worker,
        reviewer: &mut reviewer,
    };
    let seeded = seed_tickets::seed_all(&mut actors).await;
    (project_brief_bytes, epics, seeded)
}

pub(super) async fn wait_zero_connections(endpoint: &PgConnectOptions, db_name: &str) {
    let mut control = PgConnection::connect_with(endpoint)
        .await
        .expect("control PG connect");
    for _ in 0..40 {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()",
        )
        .bind(db_name)
        .fetch_one(&mut control)
        .await
        .expect("check active template connections");
        if count == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

pub(super) fn build_scenario_inputs(project_brief_bytes: usize, seeded: &SeededTickets) -> Value {
    json!({
        "projects": 2,
        "project_brief_bytes": project_brief_bytes,
        "pinned_decisions": 5,
        "statuses": 5,
        "tags": 6,
        "agent_rule_changes": "allowed",
        "epics": 3,
        "tickets_total": 30,
        "tickets_by_state": {
            "queued_ready": 10, "queued_draft": 2, "active": 4,
            "review": 4, "blocked": 2, "done": 8,
        },
        "prerequisite_links": {"satisfied_done": 1, "open_blocking": 1},
        "ticket_brief_bytes": seeded.ticket_brief_bytes,
        "acceptance_items_per_ticket": 3,
        "tickets_with_notes": seeded.tickets_with_notes,
        "seeded_notes_total": seeded.seeded_notes_total,
        "preexisting_triages": {
            "unstarted_plan_members": 4,
            "active_orchestrated_members": 3,
        },
        "enrolled_sessions": {
            "coordinator": ["worker", "orchestrator"],
            "worker": ["worker"],
            "reviewer": ["reviewer"],
        },
        "synthetic_attachment_bytes": WORKFLOW_ATTACHMENT_TEXT.len(),
        "synthetic_review_report_bytes": WORKFLOW_REVIEW_BODY.len(),
    })
}

fn caps_for(roles: &[&str]) -> BTreeSet<String> {
    roles
        .iter()
        .flat_map(|role| catalog_capabilities(role))
        .map(str::to_owned)
        .collect()
}

fn session_binding(roles: &[&str], capabilities: BTreeSet<String>) -> BrokerBinding {
    BrokerBinding {
        provider: "codex".to_owned(),
        native_installation: "effort-container".to_owned(),
        conversation: Uuid::new_v4().to_string(),
        subagent: None,
        parent_session: None,
        workspace_id: "effort-ws-syn".to_owned(),
        root_ref: "effort-root-syn".to_owned(),
        root_fingerprint: Digest::hash(b"effort-root-syn"),
        binding_scope: "codex_container".to_owned(),
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
        capabilities,
    }
}

async fn label_sessions(
    pool: &PgPool,
    coord: &Credentials,
    worker: &Credentials,
    reviewer: &Credentials,
) {
    for (session_id, label) in [
        (&coord.issuer_id, "Synthetic Coordinator"),
        (&worker.issuer_id, "Synthetic Worker"),
        (&reviewer.issuer_id, "Synthetic Reviewer"),
    ] {
        sqlx::query(
            "UPDATE checklist.sessions
             SET details = details || jsonb_build_object('label', $2)
             WHERE id = $1",
        )
        .bind(session_id)
        .bind(label)
        .execute(pool)
        .await
        .expect("label synthetic session");
    }
}

async fn configure_project_context(coord: &mut AgentClient, project_id: &str) -> usize {
    let mut brief = String::from(
        "Synthetic baseline project brief describing module ownership, release discipline, \
         immutable evidence capture, and deterministic workflow measurement boundaries. ",
    );
    while brief.len() < PROJECT_BRIEF_TARGET {
        brief.push_str(
            "Every synthetic workflow run exercises real MCP discovery and command routes. ",
        );
    }
    brief.truncate(PROJECT_BRIEF_TARGET);
    let pins: Vec<Value> = (1..=5)
        .map(|i| {
            json!({
                "title": format!("Synthetic pinned decision {i}"),
                "body": format!("Synthetic policy guideline #{i}: keep changes scoped, measured, and independently verified."),
                "task_kinds": ["work"], "tag_ids": [],
            })
        })
        .collect();
    let _ = coord
        .call_tool(
            "seed_project_edit",
            "project_edit",
            json!({
                "project_id": project_id, "expected_revision": 1,
                "brief": brief, "pinned_decisions": pins,
            }),
        )
        .await;
    brief.len()
}

async fn create_six_tags(coord: &mut AgentClient, project_id: &str) -> [String; 6] {
    let names = ["backend", "frontend", "protocol", "perf", "docs", "testing"];
    let mut ids = Vec::with_capacity(6);
    for (idx, name) in names.iter().enumerate() {
        let (res, _) = coord
            .call_tool(
                "seed_tag",
                "tag_create",
                json!({
                    "project_id": project_id, "name": name, "color": "blue",
                    "expected_revision": (idx as i64) + 1,
                }),
            )
            .await;
        ids.push(res["data"]["id"].as_str().expect("tag id").to_owned());
    }
    ids.try_into().expect("6 tag IDs")
}

async fn create_three_epics(coord: &mut AgentClient, project_id: &str) -> [String; 3] {
    let names = [
        "Core Protocol Surfaces",
        "Workflow Execution & Handoffs",
        "Evidence & Review Pipelines",
    ];
    let mut ids = Vec::with_capacity(3);
    for name in names {
        let (res, _) = coord
            .call_tool(
                "seed_epic",
                "epic_create",
                json!({"project_id": project_id, "name": name}),
            )
            .await;
        ids.push(res["data"]["id"].as_str().expect("epic id").to_owned());
    }
    ids.try_into().expect("3 epic IDs")
}
