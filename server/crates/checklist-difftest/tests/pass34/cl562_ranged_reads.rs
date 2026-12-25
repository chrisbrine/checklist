//! End-to-end PG 19 + MCP tests for CL-562 (ranged reads, revision checks, and failure context).

use super::harness::*;
use checklist_api_objects::object_routes::{AttachmentCommand, ObjectCommands};
use checklist_domain::evidence_wire::{LeaseSelector, enrich_transfer_unavailable};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use std::sync::Arc;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let managed_body = make_payload("managed-evidence-line", 350);
    let (att_id, att_sha, _) = env.upload_attachment(
        &env.worker_a, mcp_a, TASK_1, ("managed.log", &managed_body, Some("Ranged read fixture")),
    ).await;
    verify_full_and_ranged_parity(env, mcp_a, &att_id, &managed_body, &att_sha).await;

    let (claim_a, tok_a, _) = env.claim_ticket(mcp_a, TASK_1).await;
    let (man_id, rr_id, _, _) = env.submit_artifact(&env.worker_a, mcp_a, TASK_1, (&claim_a, &tok_a), ("sub.txt", b"sub")).await;
    let (rev_claim, rev_tok) = env.claim_review(mcp_b, TASK_1, &rr_id, &man_id).await;
    let rev_body = String::from_utf8(make_payload("reviewer-report-line", 180)).unwrap();
    let rev_ev = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": rev_claim, "claim_token": rev_tok,
        "title": "Large reviewer report", "body": rev_body
    })).await["data"].clone();
    let rev_att = rev_ev["id"].as_str().unwrap();
    let rev_sha = rev_ev["sha256"].as_str().unwrap();
    verify_full_and_ranged_parity(env, mcp_b, rev_att, rev_body.as_bytes(), rev_sha).await;

    verify_refusal_enrichment(env, mcp_a, &att_id).await;
    verify_stale_lease_and_object_changed(env, &att_id).await;
}

fn make_payload(prefix: &str, lines: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..lines {
        out.extend_from_slice(format!("{prefix}-{i:04}: deterministic pass34 bytes\n").as_bytes());
    }
    out
}

async fn verify_full_and_ranged_parity(
    env: &Pass34Env, mcp: &mut Mcp, att_id: &str, expected: &[u8], expected_sha: &str,
) {
    let meta = env.ok(mcp, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "metadata"
    })).await["data"].clone();
    let rev = meta["revision"].as_i64().unwrap();
    assert_eq!(meta["size"].as_u64().unwrap(), expected.len() as u64);
    assert_eq!(meta["sha256"], expected_sha);

    let full = env.ok(mcp, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id,
        "representation": "original", "expected_revision": rev
    })).await["data"].clone();
    assert_eq!(full["revision"], rev);
    let full_bytes = env.download_transfer(&full["transfer"]).await;
    assert_eq!(full_bytes, expected);
    assert_eq!(Digest::hash(&full_bytes).to_string(), expected_sha);
    env.ok(mcp, "attachment_read_release", json!({
        "project_id": PROJECT, "read_hold_id": full["read_hold_id"]
    })).await;

    let ranged_bytes = read_all_chunks(env, mcp, att_id, rev, 1500).await;
    assert_eq!(ranged_bytes, full_bytes, "ranged concat must match full read byte-for-byte");
    assert_eq!(Digest::hash(&ranged_bytes).to_string(), expected_sha);
}

async fn read_all_chunks(
    env: &Pass34Env, mcp: &mut Mcp, att_id: &str, rev: i64, chunk: u64,
) -> Vec<u8> {
    let (mut offset, mut out) = (0_u64, Vec::new());
    loop {
        let data = env.ok(mcp, "attachment_read", json!({
            "project_id": PROJECT, "attachment_id": att_id, "representation": "original",
            "expected_revision": rev, "offset": offset, "length": chunk
        })).await["data"].clone();
        assert_eq!((&data["revision"], &data["offset"]), (&json!(rev), &json!(offset)));
        let bytes = env.download_transfer(&data["transfer"]).await;
        assert_eq!(bytes.len() as u64, data["length"].as_u64().unwrap());
        assert_eq!(Digest::hash(&bytes).to_string(), data["chunk_sha256"].as_str().unwrap());
        out.extend_from_slice(&bytes);
        let eof = data["eof"].as_bool().unwrap();
        offset = data["next_offset"].as_u64().unwrap();
        env.ok(mcp, "attachment_read_release", json!({
            "project_id": PROJECT, "read_hold_id": data["read_hold_id"]
        })).await;
        if eof {
            break;
        }
    }
    out
}

async fn verify_refusal_enrichment(env: &Pass34Env, mcp_a: &mut Mcp, att_id: &str) {
    let rev_err = env.err(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id,
        "representation": "original", "expected_revision": 999
    })).await;
    assert_refusal_shape(&rev_err, "REVISION_CONFLICT", att_id, "attachment_read");
    assert_eq!(rev_err["error"]["details"]["affected_selector"]["expected_revision"], 999);
    assert_eq!(rev_err["error"]["details"]["next_step"]["arguments"]["representation"], "metadata");

    let mut mcp_beta = env.mcp(&env.worker_beta);
    let forb = env.err(&mut mcp_beta, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "original"
    })).await;
    assert_refusal_shape(&forb, "FORBIDDEN", att_id, "project_list");

    let missing = env.err(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": "nonexistent-att-562", "representation": "original"
    })).await;
    assert_refusal_shape(&missing, "NOT_FOUND", "nonexistent-att-562", "attachment_list");

    sqlx::query("UPDATE checklist.attachments SET availability='original_cleaned' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att_id).execute(&env.fixture.pool).await.unwrap();
    let cleaned = env.err(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "original"
    })).await;
    assert_refusal_shape(&cleaned, "ORIGINAL_CLEANED", att_id, "attachment_read");
    assert_eq!(cleaned["error"]["details"]["next_step"]["arguments"]["representation"], "metadata");
    assert!(cleaned.get("data").is_none(), "must never substitute preview bytes");
}

fn assert_refusal_shape(err: &Value, code: &str, att_id: &str, next_tool: &str) {
    assert_eq!(err["error"]["code"], code, "{err}");
    let details = &err["error"]["details"];
    assert_eq!(details["affected_selector"]["attachment_id"], att_id, "{details}");
    assert_eq!(details["next_step"]["tool"], next_tool, "{details}");
    assert!(details["next_step"]["reason"].is_string(), "{details}");
}

async fn verify_stale_lease_and_object_changed(env: &Pass34Env, att_id: &str) {
    sqlx::query("UPDATE checklist.attachments SET availability='available' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att_id).execute(&env.fixture.pool).await.unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.p34_close_hold() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             UPDATE checklist.storage_holds SET state='released', revision=revision+1
                 WHERE id=NEW.id;
             RETURN NULL;
         END $$;
         CREATE TRIGGER p34_close_hold AFTER INSERT ON checklist.storage_holds
             FOR EACH ROW WHEN (NEW.kind = 'reader') EXECUTE FUNCTION checklist.p34_close_hold();",
    ).execute(&env.fixture.pool).await.unwrap();

    let buckets = BucketNames::new("effort-managed", "effort-exports").unwrap();
    let maint = Maintenance::new(
        MaintenanceEndpoint { url: "http://127.0.0.1:1", region: "r", key: "k", secret: "s", ca: None },
        buckets.clone(), env.fixture.pool.clone(),
    ).unwrap();
    let signer = Signer::new("https://edge.example", "r", "k", "s", buckets.clone()).unwrap();
    let cmds = ObjectCommands::new(env.fixture.service.clone(), env.fixture.pool.clone(), Arc::new(Objects::new(buckets, maint, Some(signer))));
    let args = json!({"attachment_id": att_id, "representation": "original"});
    let signed = crate::identity_fixture::sign_command(&env.fixture, "attachment_read", Some(PROJECT), &args).await;
    let reply = cmds.attachment(&env.fixture.owner.access_token, PROJECT, AttachmentCommand::read(args).unwrap(), signed.mutation()).await.unwrap();
    sqlx::raw_sql("DROP TRIGGER p34_close_hold ON checklist.storage_holds; DROP FUNCTION checklist.p34_close_hold();")
        .execute(&env.fixture.pool).await.unwrap();

    assert!(reply["data"].get("transfer").is_none(), "closed hold must not sign a transfer");
    let unavail = &reply["data"]["transfer_unavailable"];
    assert_eq!(unavail["reason"], "read_hold_closed");
    assert_eq!(unavail["affected_selector"]["attachment_id"], att_id);
    assert_eq!(unavail["next_step"]["tool"], "attachment_read");
    assert_eq!(unavail["next_step"]["arguments"]["representation"], "original");

    let mut details = json!({});
    let sel = LeaseSelector { project_id: PROJECT, attachment_id: att_id, representation: "original", object_version: 2 };
    enrich_transfer_unavailable(&mut details, &sel, (0, 64), &json!({"transfer_unavailable": {"reason": "object_changed"}}));
    assert_eq!((&details["reason"], &details["affected_selector"]["object_version"]), (&json!("object_changed"), &json!(2)));
    assert_eq!(details["next_step"]["arguments"]["representation"], "metadata");
}
