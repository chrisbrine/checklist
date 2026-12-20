//! Regression tests for nullable `tickets.priority` and `tickets.kind` ordering,
//! work-kind pinned decision matching, importer normalization, and migration 070242 (CL-773).

use super::*;

mod importer_backfill;
mod ordering;

pub(super) const EPIC: &str = "cl773-epic";
pub(super) const TRIAGE: &str = "cl773-triage";

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    seed_base(&fixture).await;
    let worker = fixture.agent(WORKER, "worker", &["full"]).await;
    let reviewer = fixture.agent(REVIEWER, "worker", &["full"]).await;
    let owner = mint_owner_token(&fixture).await;

    check_work_kind_pinned_decisions(&fixture, &worker).await;
    ordering::check_all(&fixture, &worker, &reviewer, &owner).await;
    importer_backfill::check_all(&fixture).await;
}

async fn seed_base(fixture: &Fixture) {
    let db = &fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'queued',1,'Queued','queued',0),
               ($1,'active',1,'Active','active',1),
               ($1,'blocked',1,'Blocked','blocked',2)",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,$2,'CORE-E1',1,'CL-773 Epic')",
    )
    .bind(PROJECT)
    .bind(EPIC)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,$2,'CORE-T1',1,'CL-773 Triage')",
    )
    .bind(PROJECT)
    .bind(TRIAGE)
    .execute(db)
    .await
    .unwrap();
}

async fn check_work_kind_pinned_decisions(fixture: &Fixture, worker: &str) {
    seed_pinned_decisions(fixture).await;
    insert_ticket(
        fixture,
        TicketSeed {
            id: "cl773-null-kind",
            key: "CORE-700",
            epic: EPIC,
            status: "queued",
            kind: None,
            priority: None,
            sort_order: 1,
        },
    )
    .await;

    let resumed = call_ok(
        fixture,
        worker,
        "work_resume",
        json!({"project_id": PROJECT, "task_id": "cl773-null-kind"}),
    )
    .await;
    assert_eq!(resumed["target"]["priority"], "normal", "{resumed}");
    assert_pin_ids(&resumed["relevant_decisions"], &["cl773-work-pin"]);

    let ctx = call_ok(
        fixture,
        worker,
        "task_context",
        json!({"project_id": PROJECT, "task_id": "cl773-null-kind", "detail_level": "summary"}),
    )
    .await;
    assert_pin_ids(&ctx["project"]["pinned_decisions"], &["cl773-work-pin"]);
}

async fn seed_pinned_decisions(fixture: &Fixture) {
    let pins = json!([
        {
            "id": "cl773-work-pin",
            "title": "Work kind decision",
            "body": "Applies to work tickets including NULL-kind rows",
            "task_kinds": ["work"],
            "tag_ids": [],
            "revision": 1,
            "origin": "human_ui"
        },
        {
            "id": "cl773-bug-pin",
            "title": "Bug kind decision",
            "body": "Applies only to bug tickets",
            "task_kinds": ["bug"],
            "tag_ids": [],
            "revision": 1,
            "origin": "human_ui"
        }
    ]);
    sqlx::query(
        "UPDATE checklist.projects
         SET details = jsonb_set(COALESCE(details,'{}'::jsonb), '{pinned_decisions}', $2::jsonb, true)
         WHERE id = $1",
    )
    .bind(PROJECT)
    .bind(pins)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

fn assert_pin_ids(decisions: &Value, expected: &[&str]) {
    let ids: Vec<&str> = decisions
        .as_array()
        .expect("pinned decisions array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, expected, "unexpected pinned decisions: {decisions}");
}

pub(super) struct TicketSeed<'a> {
    pub id: &'a str,
    pub key: &'a str,
    pub epic: &'a str,
    pub status: &'a str,
    pub kind: Option<&'a str>,
    pub priority: Option<&'a str>,
    pub sort_order: i64,
}

pub(super) async fn insert_ticket(fixture: &Fixture, seed: TicketSeed<'_>) {
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,sort_order)
         VALUES($1,$2,$3,1,$4,$5,$6,'CL-773 fixture brief',$7,$8,'ready',$9)",
    )
    .bind(PROJECT)
    .bind(seed.id)
    .bind(seed.key)
    .bind(seed.epic)
    .bind(seed.status)
    .bind(format!("Ticket {}", seed.key))
    .bind(seed.kind)
    .bind(seed.priority)
    .bind(seed.sort_order)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(super) async fn call_ok(fixture: &Fixture, token: &str, name: &str, args: Value) -> Value {
    let reply = fixture.call(token, name, args, JSON, "").await;
    assert!(reply.get("error").is_none(), "{name} failed: {reply}");
    reply
}

async fn mint_owner_token(fixture: &Fixture) -> String {
    let device = "cl773-owner-device";
    let family = Uuid::new_v4();
    let token_id = Uuid::new_v4();
    let secret = [0x73_u8; 32];
    let verifier = owner_verifier(fixture.identity, token_id, &secret);
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES($1,'owner','owner_device',1,statement_timestamp())",
    )
    .bind(device)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES($1,$2,1,'[\"full\"]')",
    )
    .bind(PROJECT)
    .bind(device)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch)
         VALUES($1,$2,$3,1)",
    )
    .bind(family)
    .bind(device)
    .bind(fixture.identity.incarnation)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.auth_tokens(id,family_id,issuer_id,issuer_generation,audience,kind,
            verifier,verifier_version,expires_at,absolute_expires_at)
         VALUES($1,$2,$3,1,'owner','access',$4,1,now()+interval '10 min',now()+interval '1 hour')",
    )
    .bind(token_id)
    .bind(family)
    .bind(device)
    .bind(verifier.as_bytes())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    format!("owner.access.{token_id}.{}", encode_secret(&secret))
}

fn owner_verifier(identity: Identity, token: Uuid, secret: &[u8; 32]) -> Digest {
    let mut message = b"checklist:identity:verifier:v1\0".to_vec();
    message.extend_from_slice(identity.server_id.as_bytes());
    message.extend_from_slice(identity.incarnation.as_bytes());
    message.extend_from_slice(token.as_bytes());
    message.extend_from_slice(b"token:owner:access\0");
    message.extend_from_slice(secret);
    hmac(&VERIFIER, &message)
}
