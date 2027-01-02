//! Acceptance [0] & [1]: representative corpus, matched evidence, classification, archive toggle, and paging.

use super::env::{Cl725Env, EPIC_STORAGE, Mcp, PROJECT, TicketSpec, Value, json};

const DECOYS: &[(&str, &str, &str, &str)] = &[
    (
        "t-noise1",
        "CL-310",
        "Fix icon upload thumbnail validation error",
        "Check image dimensions above 2048 pixels.",
    ),
    (
        "t-noise2",
        "CL-311",
        "Add ticket check for server update test",
        "Generic server update test flow.",
    ),
    (
        "t-noise3",
        "CL-312",
        "Garage bucket lifecycle retention pruning",
        "Schedule orphaned sealed object pruning on HDD.",
    ),
];

pub(super) async fn run(env: &Cl725Env, mcp: &mut Mcp) {
    seed_primary_tickets(env).await;
    seed_decoy_and_archived(env).await;
    seed_evidence_and_pins(env).await;
    check_ranked_matches_and_evidence(env, mcp).await;
    check_archive_toggle_and_paging(env, mcp).await;
    check_seed_task_relations(env, mcp).await;
}

async fn seed_primary_tickets(env: &Cl725Env) {
    let long_brief = format!(
        "Preserve active search filters and archived flag when CURSOR_RESET triggers during ticket pagination. {}",
        "Detailed diagnostic history note. ".repeat(16)
    );
    let specs = [
        TicketSpec::active(
            "t-dup",
            "CL-705",
            "queued",
            "Fix stale cursor reset dropping search filters in task_list",
            &long_brief,
            json!(["Preserve active text and status filters across CURSOR_RESET without dropping results"]),
        ),
        TicketSpec::active(
            "t-done",
            "CL-612",
            "done",
            "Cursor reset recovery for filtered ticket pagination",
            "Previously completed fix for ticket_page query filter retention on CURSOR_RESET.",
            json!(["Pagination recovers cleanly from CURSOR_RESET while keeping filters intact"]),
        ),
        TicketSpec::active(
            "t-part",
            "CL-642",
            "active",
            "Safe CURSOR_RESET refresh in changes_list feed",
            "Handle opaque cursor expiration in activity change feed without acknowledging deliveries.",
            json!(["Refresh cursor safely on CURSOR_RESET without dropping unread alerts"]),
        ),
    ];
    for spec in specs {
        env.insert_ticket(spec).await;
    }
    env.insert_relation(PROJECT, "rel-dup-done", ("t-dup", "t-done", "related_to"), false)
        .await;
}

async fn seed_decoy_and_archived(env: &Cl725Env) {
    env.insert_ticket(
        TicketSpec::active(
            "t-arch",
            "CL-401",
            "done",
            "Legacy cursor reset pagination filter retention",
            "Archived historical fix for cursor reset losing search filters on task_list.",
            json!(["Archived filter retention requirement"]),
        )
        .archived(),
    )
    .await;
    for &(id, key, title, brief) in DECOYS {
        let spec = TicketSpec::active(id, key, "queued", title, brief, json!(["Unrelated acceptance"]))
            .with_epic(EPIC_STORAGE);
        env.insert_ticket(spec).await;
    }
}

async fn seed_evidence_and_pins(env: &Cl725Env) {
    let pool = &env.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,created_at,details)
         VALUES($1,'f-open-1',1,'t-dup','review','blocking','open',statement_timestamp(),
                '{\"description\":\"Cursor reset drops archived filter when page_size changes.\"}'::jsonb)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    let digest = checklist_domain::identity::Digest::hash(b"manifest-done");
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES($1,'m-done-1',1,'t-done',$2,1,statement_timestamp(),
                '{\"evidence\":{\"acceptance_evidence\":[{\"item\":0,\"limitation\":\"Only tested single-project cursor resets, not cross-project views.\"}]}}'::jsonb)",
    )
    .bind(PROJECT)
    .bind(digest.as_bytes())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(project_id,id,revision,family,task_id,created_at,details)
         VALUES($1,'ckpt-1',1,'checkpoint','t-part',statement_timestamp(),
                '{\"open_issues\":[{\"severity\":\"non_blocking\",\"summary\":\"Cursor reset race during live SSE burst.\"}]}'::jsonb)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    let pins = json!([
        {"id": "pin-owner", "title": "Cursor reset rule", "body": "Preserve active search filters across CURSOR_RESET.", "origin": "owner_verified", "revision": 2, "task_kinds": [], "tag_ids": []},
        {"id": "pin-agent", "title": "Agent pagination note", "body": "Document cursor paging limits on task_list.", "origin": "agent", "revision": 1, "task_kinds": [], "tag_ids": []}
    ]);
    sqlx::query(
        "UPDATE checklist.projects SET details = jsonb_set(details, '{pinned_decisions}', $2, true) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(pins)
    .execute(pool)
    .await
    .unwrap();
}

async fn check_ranked_matches_and_evidence(env: &Cl725Env, mcp: &mut Mcp) {
    let mut args = json!({
                "project_id": PROJECT,
                "title": "Fix stale cursor reset losing search filters on task_list",
                "body": "When CURSOR_RESET triggers during pagination, preserve active filters.",
                "acceptance": ["Preserve active text and status filters across CURSOR_RESET"],
                "paths": ["server/crates/checklist-store-project-service/src/projects/ticket_page/query.rs"]
            });
    let out = env.call_ok(mcp, "task_find_related", args.clone()).await;
    args["projection"] = json!("summary_v1");
    let short = env.call_ok(mcp, "task_find_related", args).await;
    assert_eq!(short["relevant_decisions"], out["relevant_decisions"]);
    assert_eq!(short["summary"], out["summary"]);
    for (index, full) in out["candidates"].as_array().unwrap().iter().enumerate() {
        let compact = &short["candidates"][index];
        assert_eq!(compact["task_id"], full["task_id"]);
        assert_eq!(compact["current_status"], full["current_status"]);
        assert!(compact.get("brief_excerpt").is_none());
        assert_compact_evidence(&full["matched_evidence"], &compact["matched_evidence"]);
    }
    assert_eq!(out["read_only"], true);
    assert_eq!(out["grants_authority"], false);
    assert_eq!(out["include_archived"], false);
    assert_candidate_evidence(&out);
}

fn assert_compact_evidence(full: &Value, compact: &Value) {
    for (kind, items) in full.as_object().unwrap() {
        let expected = items.as_array().unwrap();
        let actual = compact[kind].as_array().unwrap();
        assert_eq!(actual.len(), expected.len());
        for (item,row) in expected.iter().zip(actual) {
            assert_pointer(item, row);
        }
    }
}

fn assert_pointer(item: &Value, row: &Value) {
    assert!(row.get("excerpt").is_none());
    for key in ["item", "finding_id", "severity", "gate", "relation_id", "required", "verdict", "id"] {
        assert_eq!(row[key], item[key]);
    }
    assert_eq!(row["record_id"], item["source_ref"]["record_id"]);
}

fn assert_candidate_evidence(out: &Value) {
    let cands = out["candidates"].as_array().unwrap();
    assert!(!cands.is_empty(), "{out}");
    assert_top_duplicate(&cands[0]);
    let done = cands.iter().find(|c| c["key"] == "CL-612").expect("completed CL-612");
    assert_eq!(done["current_status"]["previously_completed"], true);
    assert!(!done["matched_evidence"]["known_limitations"].as_array().unwrap().is_empty());
    let part = cands.iter().find(|c| c["key"] == "CL-642").expect("partial CL-642");
    assert_eq!(part["classification"], "related");
    assert!(!part["matched_evidence"]["known_limitations"].as_array().unwrap().is_empty());
    assert_no_decoys_and_pins(cands, out);
}

fn assert_top_duplicate(top: &Value) {
    assert_eq!(top["key"], "CL-705");
    assert_eq!(top["classification"], "likely_duplicate");
    assert_eq!(top["brief_excerpt"]["truncated"], true);
    assert!(!top["matched_evidence"]["acceptance_requirements"].as_array().unwrap().is_empty());
    assert_eq!(top["matched_evidence"]["unresolved_findings"][0]["finding_id"], "f-open-1");
    assert_eq!(top["matched_evidence"]["relations"][0]["related_task_key"], "CL-612");
    assert_eq!(top["source_ref"]["read_tool"], "task_context");
}

fn assert_no_decoys_and_pins(cands: &[Value], out: &Value) {
    let bad = |c: &Value| matches!(c["key"].as_str(), Some("CL-310" | "CL-311" | "CL-312" | "CL-401"));
    assert!(!cands.iter().any(bad));
    let pins = out["relevant_decisions"].as_array().unwrap();
    assert!(pins.iter().any(|p| p["decision_id"] == "pin-owner" && p["owner_verified"] == true));
    assert!(pins.iter().any(|p| p["decision_id"] == "pin-agent" && p["owner_verified"] == false));
}

async fn check_archive_toggle_and_paging(env: &Cl725Env, mcp: &mut Mcp) {
    let args = json!({
        "project_id": PROJECT,
        "title": "Fix stale cursor reset losing search filters on task_list",
        "include_archived": true,
        "limit": 2
    });
    let p1 = env.call_ok(mcp, "task_find_related", args.clone()).await;
    assert_eq!(p1["page"]["returned"], 2);
    assert_eq!(p1["page"]["has_more"], true);
    let cursor = p1["page"]["next_cursor"].as_str().unwrap().to_owned();
    let mut page2_args = args;
    page2_args["cursor"] = json!(cursor);
    let p2 = env.call_ok(mcp, "task_find_related", page2_args).await;
    let mut keys: Vec<&str> = p1["candidates"].as_array().unwrap().iter().filter_map(|c| c["key"].as_str()).collect();
    keys.extend(p2["candidates"].as_array().unwrap().iter().filter_map(|c| c["key"].as_str()));
    assert!(keys.contains(&"CL-401"), "archived ticket missing: {keys:?}");
    let unique: std::collections::BTreeSet<_> = keys.iter().copied().collect();
    assert_eq!(unique.len(), keys.len(), "paged results must not duplicate rows");
}

async fn check_seed_task_relations(env: &Cl725Env, mcp: &mut Mcp) {
    let out = env
        .call_ok(mcp, "task_find_related", json!({"project_id": PROJECT, "task_id": "CL-705"}))
        .await;
    let cands = out["candidates"].as_array().unwrap();
    assert!(!cands.iter().any(|c| c["key"] == "CL-705"), "seed task must be excluded");
    assert!(cands.iter().any(|c| c["key"] == "CL-612"), "related ticket must surface");
}
