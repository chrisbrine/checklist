//! Acceptance [1]: grants, restricted evidence, revocation, deleted content, cursor binding, and provenance.

use super::env::{Cl725Env, EPIC_BETA, Mcp, OTHER_PROJECT, PROJECT, TicketSpec, json};
use uuid::Uuid;

pub(super) async fn run(env: &Cl725Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    seed_live_tickets(env).await;
    seed_deleted_and_foreign(env).await;
    seed_messages_and_requests(env).await;
    check_project_grants_and_foreign_keys(env).await;
    check_deleted_and_trashed_exclusion(env, mcp_a).await;
    for summary in [false,true] {
        check_restricted_evidence_and_provenance(env, mcp_a, mcp_b, summary).await;
    }
    check_cursor_scope_and_revocation(env, mcp_a, mcp_b).await;
}

async fn seed_live_tickets(env: &Cl725Env) {
    env.insert_ticket(TicketSpec::active(
        "sec-live",
        "CL-810",
        "active",
        "Rotate S3 transfer edge signing keys safely",
        "Rotate signing keys on checklist-transfer-edge without dropping in-flight downloads.",
        json!(["Zero dropped downloads during transfer edge key rotation"]),
    ))
    .await;
    env.insert_ticket(TicketSpec::active(
        "sec-live-2",
        "CL-811",
        "queued",
        "Audit transfer edge signing key rotation runbook",
        "Verify rotation steps for transfer edge signing keys.",
        json!(["Document transfer edge key rotation"]),
    ))
    .await;
}

async fn seed_deleted_and_foreign(env: &Cl725Env) {
    env.insert_ticket(
        TicketSpec::active(
            "sec-trashed",
            "CL-812",
            "queued",
            "Rotate S3 transfer edge signing keys safely",
            "Trashed duplicate secret content that must never leak.",
            json!(["Trashed acceptance item"]),
        )
        .trashed(),
    )
    .await;
    env.insert_ticket(
        TicketSpec::active(
            "sec-purged",
            "CL-813",
            "done",
            "Rotate S3 transfer edge signing keys safely",
            "Purged content that must never leak.",
            json!(["Purged acceptance item"]),
        )
        .purged(),
    )
    .await;
    env.insert_ticket(
        TicketSpec::active(
            "beta-secret",
            "BETA-99",
            "active",
            "Rotate S3 transfer edge signing keys safely",
            "Foreign project secret ticket.",
            json!(["Foreign project acceptance"]),
        )
        .in_project(OTHER_PROJECT, EPIC_BETA),
    )
    .await;
    env.insert_relation(
        PROJECT,
        "rel-to-trash",
        ("sec-live", "sec-trashed", "related_to"),
        false,
    )
    .await;
}

async fn seed_messages_and_requests(env: &Cl725Env) {
    let pool = &env.fixture.pool;
    let proof_pub = insert_owner_proof(pool, PROJECT).await;
    let proof_priv = insert_owner_proof(pool, PROJECT).await;
    let proof_ret = insert_owner_proof(pool, PROJECT).await;
    let proof_ans = insert_owner_proof(pool, PROJECT).await;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,effective_audience,body,requires_action,created_at)
         VALUES($1,'msg-owner-pub',1,'sec-live','owner','owner','owner_verified',$2,'direction','all','Keep dual-key overlap for 24h.',true,statement_timestamp())",
    ).bind(PROJECT).bind(proof_pub).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,effective_audience,body,requires_action,created_at)
         VALUES($1,'msg-owner-priv',1,'sec-live','owner','owner','owner_verified',$2,'direction','holder','Session-restricted private guidance.',true,statement_timestamp())",
    ).bind(PROJECT).bind(proof_priv).execute(pool).await.unwrap();
    sqlx::query(
        "WITH alloc AS (
            UPDATE checklist.installation SET event_head = event_head + 1
            RETURNING event_head AS seq, statement_timestamp() AS ts
         ),
         ev_id AS (
            INSERT INTO checklist.event_ids(id, seq, occurred_at)
            SELECT 'ev-msg-owner-priv', seq, ts FROM alloc
            RETURNING id, seq, occurred_at
         )
         INSERT INTO checklist.events
            (seq, occurred_at, id, project_id, entity_id, actor, kind, entity_kind, entity_revision, visibility, visibility_key, owner_proof_id, payload)
         SELECT seq, occurred_at, id, $1, 'msg-owner-priv', 'owner', 'message_saved', 'message', 1, 'session', $2, $3, '{}'::jsonb
         FROM ev_id",
    ).bind(PROJECT).bind(&env.worker_a.issuer_id).bind(proof_priv).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,effective_audience,body,requires_action,created_at,details)
         VALUES($1,'msg-retracted',1,'sec-live','owner','owner','owner_verified',$2,'direction','all','Retracted owner note.',true,statement_timestamp(),'{\"retracted\":true}'::jsonb)",
    ).bind(PROJECT).bind(proof_ret).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
         VALUES($1,'hr-ticket',1,'sec-live','owner','owner',1,false,'answered',statement_timestamp(),'{\"title\":\"Rotation window\"}'::jsonb),
               ($1,'hr-ticketless',1,NULL,'owner','owner',1,false,'answered',statement_timestamp(),'{\"title\":\"Owner-only secret\"}'::jsonb)",
    ).bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,proof_id,created_at,payload)
         VALUES($1,'rr-verified','hr-ticket',1,1,'owner_verified',$2,statement_timestamp(),'{\"action\":\"send\",\"note\":\"Approve 24h overlap.\"}'::jsonb),
               ($1,'rr-legacy','hr-ticket',1,1,'legacy_human',NULL,statement_timestamp(),'{\"action\":\"send\",\"note\":\"Imported legacy note.\"}'::jsonb)",
    ).bind(PROJECT).bind(proof_ans).execute(pool).await.unwrap();
}

async fn insert_owner_proof(pool: &sqlx::PgPool, project: &str) -> Uuid {
    let cid = Uuid::new_v4();
    let inc: Uuid = sqlx::query_scalar("SELECT incarnation FROM checklist.installation")
        .fetch_one(pool)
        .await
        .unwrap();
    let dev: String = sqlx::query_scalar("SELECT id::text FROM checklist.issuer_bindings LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    let digest = vec![7u8; 32];
    let sig = vec![9u8; 64];
    sqlx::query(
        "INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,command_id,action,project_id,incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
         VALUES($1,$2,1,'owner',$3,'message_send',$4,$5,$6,$6,$7,'{}'::jsonb,statement_timestamp())",
    )
    .bind(cid)
    .bind(dev)
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(inc)
    .bind(&digest)
    .bind(&sig)
    .execute(pool)
    .await
    .unwrap();
    cid
}

async fn check_project_grants_and_foreign_keys(env: &Cl725Env) {
    let mut alpha_mcp = env.mcp(&env.alpha_only);
    let denied = env
        .call_err(
            &mut alpha_mcp,
            "task_find_related",
            json!({"project_id": OTHER_PROJECT, "title": "Rotate S3 transfer edge signing keys"}),
        )
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");
    let scoped = env
        .call_ok(
            &mut alpha_mcp,
            "task_find_related",
            json!({"project_id": PROJECT, "keys": ["BETA-99"], "title": "Rotate S3 transfer edge signing keys safely"}),
        )
        .await;
    let cands = scoped["candidates"].as_array().unwrap();
    assert!(
        !cands.iter().any(|c| c["key"] == "BETA-99"),
        "foreign key leaked: {scoped}"
    );
}

async fn check_deleted_and_trashed_exclusion(env: &Cl725Env, mcp_a: &mut Mcp) {
    let out = env
        .call_ok(
            mcp_a,
            "task_find_related",
            json!({"project_id": PROJECT, "title": "Rotate S3 transfer edge signing keys safely", "keys": ["CL-812", "CL-813"], "include_archived": true}),
        )
        .await;
    let cands = out["candidates"].as_array().unwrap();
    assert!(
        !cands
            .iter()
            .any(|c| matches!(c["key"].as_str(), Some("CL-812" | "CL-813"))),
        "{out}"
    );
    let live = cands
        .iter()
        .find(|c| c["key"] == "CL-810")
        .expect("live ticket");
    let rels = live["matched_evidence"]["relations"].as_array().unwrap();
    assert!(
        !rels.iter().any(|r| r["related_task_key"] == "CL-812"),
        "trashed target leaked"
    );
}

async fn check_restricted_evidence_and_provenance(
    env: &Cl725Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    summary: bool,
) {
    let mut args =
        json!({"project_id": PROJECT, "title": "Rotate S3 transfer edge signing keys safely"});
    if summary {
        args["projection"] = json!("summary_v1");
    }
    let out_a = env.call_ok(mcp_a, "task_find_related", args.clone()).await;
    let out_b = env.call_ok(mcp_b, "task_find_related", args).await;
    let decs_a = out_a["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "CL-810")
        .unwrap()["matched_evidence"]["decisions"]
        .as_array()
        .unwrap();
    let decs_b = out_b["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "CL-810")
        .unwrap()["matched_evidence"]["decisions"]
        .as_array()
        .unwrap();
    assert!(
        decs_a.iter().any(|d| d["id"] == "msg-owner-priv"),
        "recipient sees session direction"
    );
    assert!(
        !decs_b.iter().any(|d| d["id"] == "msg-owner-priv"),
        "restricted direction leaked"
    );
    for decs in [decs_a, decs_b] {
        if summary {
            assert!(decs.iter().all(|d| d["created_at"].is_string() && d.get("excerpt").is_none()));
        }
        assert!(
            !decs.iter().any(|d| d["id"] == "msg-retracted"),
            "retracted note leaked"
        );
        assert!(
            !decs.iter().any(|d| d["request_id"] == "hr-ticketless"),
            "ticketless leaked"
        );
        assert!(
            decs.iter()
                .any(|d| d["id"] == "rr-verified" && d["owner_verified"] == true)
        );
        assert!(
            decs.iter()
                .any(|d| d["id"] == "rr-legacy" && d["owner_verified"] == false)
        );
    }
}

async fn check_cursor_scope_and_revocation(env: &Cl725Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let base = json!({"project_id": PROJECT, "title": "transfer edge signing keys", "limit": 1});
    let p1 = env.call_ok(mcp_a, "task_find_related", base.clone()).await;
    let cursor = p1["page"]["next_cursor"].as_str().unwrap().to_owned();
    let mut wrong_caller = base.clone();
    wrong_caller["cursor"] = json!(cursor.clone());
    assert_eq!(
        env.call_err(mcp_b, "task_find_related", wrong_caller).await["error"]["code"],
        "CURSOR_RESET"
    );
    let mut flipped_arch = base;
    flipped_arch["cursor"] = json!(cursor);
    flipped_arch["include_archived"] = json!(true);
    assert_eq!(
        env.call_err(mcp_a, "task_find_related", flipped_arch).await["error"]["code"],
        "CURSOR_RESET"
    );
    sqlx::query("UPDATE checklist.project_grants SET revoked_at = statement_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&env.alpha_only.issuer_id).execute(&env.fixture.pool).await.unwrap();
    let mut alpha_mcp = env.mcp(&env.alpha_only);
    let revoked = env
        .call_err(
            &mut alpha_mcp,
            "task_find_related",
            json!({"project_id": PROJECT, "title": "transfer edge signing keys"}),
        )
        .await;
    assert_eq!(revoked["error"]["code"], "NOT_AUTHORIZED", "{revoked}");
    let denied = env.call_err(&mut alpha_mcp, "task_find_related", json!({
        "project_id": PROJECT, "title": "transfer edge signing keys", "projection":"summary_v1"
    })).await;
    assert_eq!(denied["error"]["code"], "NOT_AUTHORIZED");
}
