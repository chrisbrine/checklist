//! Pass 35 CL-588 integration tests: long-history retirement, atomic bulk cancel/undo,
//! claim conflict reporting, and trashed-ticket consistency across active/archived/mixed Triages.

use crate::harness::{Mcp, PROJECT, Pass35Env, Value, json};
use reqwest::StatusCode;
use sqlx::PgPool;
use std::time::{Duration, Instant};

const T1: &str = "cl588-t1";
const T2: &str = "cl588-t2";
const T3: &str = "cl588-t3";
const T4: &str = "cl588-t4";
const RETIRED_TOKEN: &str = "cl588-retired-epic-token";

pub(crate) async fn run(env: &Pass35Env) {
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    seed_imported_tickets(env, &mut mcp_b).await;

    verify_single_cancel_dismisses_open_actions(env, &mut mcp_a).await;
    verify_bulk_preview_and_atomic_conflict(env, &mut mcp_a).await;
    verify_bulk_cancel_and_undo_restores_blocked(env, &mut mcp_a).await;
    verify_triage_trash_and_restore_consistency(env, &mut mcp_a).await;
}

async fn seed_imported_tickets(env: &Pass35Env, mcp_b: &mut Mcp) {
    let pool = &env.fixture.pool;
    let legacy_details = json!({
        "acceptance": ["Preserve historical verdicts"],
        "acceptance_revision": 1,
        "active_verification_request_id": Value::Null,
        "legacy_notes": format!("Imported from {RETIRED_TOKEN}")
    });
    env.seed_task(PROJECT, T1, "P35A-201", "queued", legacy_details.clone()).await;
    env.seed_task(PROJECT, T2, "P35A-202", "blocked", legacy_details.clone()).await;
    env.seed_task(PROJECT, T3, "P35A-203", "queued", legacy_details.clone()).await;
    env.seed_task(PROJECT, T4, "P35A-204", "queued", legacy_details).await;

    for task in [T1, T2, T3, T4] {
        seed_long_history_and_open_actions(
            pool,
            task,
            (&env.worker_a.issuer_id, &env.worker_b.issuer_id),
            task != T4,
        )
        .await;
    }
    sqlx::query(
        "UPDATE checklist.tickets SET current_manifest_id=$2 WHERE project_id=$1 AND id=$3",
    )
    .bind(PROJECT)
    .bind(format!("{T2}-mf"))
    .bind(T2)
    .execute(pool)
    .await
    .expect("set blocked current_manifest_id");

    sqlx::query("INSERT INTO checklist.retired_epic_targets(target) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(RETIRED_TOKEN)
        .execute(pool)
        .await
        .expect("retired epic target");

    env.claim_impl(mcp_b, PROJECT, T4).await;
}

async fn seed_long_history_and_open_actions(
    pool: &PgPool,
    task: &str,
    sessions: (&str, &str),
    add_open_actions: bool,
) {
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
         SELECT $1,$2||'-att-'||n,1,$2,'implementation','finished',
                clock_timestamp() - (200 - n) * interval '1 minute', '{}'::jsonb
         FROM generate_series(1,155) n",
    )
    .bind(PROJECT).bind(task).execute(pool).await.expect("155 attempts");

    let mf = format!("{task}-mf");
    let first_att = format!("{task}-att-1");
    let closed_rr = format!("{task}-rr-closed");
    sqlx::query(
        "INSERT INTO checklist.manifests
         (project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
         VALUES($1,$2,1,$3,$4,sha256($2::bytea),1,clock_timestamp(),'{\"required_gates\":[\"review\"]}')",
    )
    .bind(PROJECT).bind(&mf).bind(task).bind(&first_att).execute(pool).await.expect("manifest");
    sqlx::query(
        "INSERT INTO checklist.review_requests
         (project_id,id,revision,task_id,manifest_id,gate,state,created_at,closed_at)
         VALUES($1,$2,1,$3,$4,'review','closed',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT).bind(&closed_rr).bind(task).bind(&mf).execute(pool).await.expect("closed rr");
    sqlx::query(
        "INSERT INTO checklist.reviews
         (project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at,details)
         VALUES($1,$2||'-verdict',1,$2,$3,$4,'historical-reviewer','review','fail',clock_timestamp(),'{}'::jsonb)",
    )
    .bind(PROJECT).bind(task).bind(&closed_rr).bind(&mf).execute(pool).await.expect("review");

    if add_open_actions {
        seed_open_actions(pool, task, (&mf, &first_att), sessions).await;
    }
}

async fn seed_open_actions(
    pool: &PgPool,
    task: &str,
    (mf, first_att): (&str, &str),
    (requester_session, target_session): (&str, &str),
) {
    sqlx::query(
        "INSERT INTO checklist.review_requests
         (project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,$2||'-rr-open',1,$2,$3,'review','queued',clock_timestamp())",
    )
    .bind(PROJECT).bind(task).bind(mf).execute(pool).await.expect("open rr");
    sqlx::query(
        "INSERT INTO checklist.human_requests
         (project_id,id,revision,task_id,requester_kind,requester_label,requester_session_id,
          form_revision,blocking,state,created_at,form)
         VALUES($1,$2||'-hr-open',1,$2,'worker','Pass35',$3,1,false,'pending',clock_timestamp(),'{\"title\":\"Old ask\"}')",
    )
    .bind(PROJECT).bind(task).bind(requester_session).execute(pool).await.expect("open hr");
    sqlx::query(
        "INSERT INTO checklist.handoffs
         (project_id,id,revision,task_id,from_attempt_id,target_session_id,target_domain,state,created_at,details)
         VALUES($1,$2||'-ho-open',1,$2,$3,$4,'codex_container','offered',clock_timestamp(),'{}'::jsonb)",
    )
    .bind(PROJECT).bind(task).bind(first_att).bind(target_session).execute(pool).await.expect("open handoff");
}

async fn verify_single_cancel_dismisses_open_actions(env: &Pass35Env, mcp_a: &mut Mcp) {
    let reply = env
        .call_ok(
            mcp_a,
            "task_transition",
            json!({
                "project_id": PROJECT, "task_id": T1, "action": "cancel",
                "expected_revision": 1, "reason": "Retire long-history ticket"
            }),
        )
        .await;
    assert_eq!(reply["command_outcome"], "succeeded", "{reply}");
    assert_open_actions_dismissed_and_reviews_kept(&env.fixture.pool, T1).await;
}

async fn assert_open_actions_dismissed_and_reviews_kept(pool: &PgPool, task: &str) {
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.review_requests
             WHERE project_id=$1 AND task_id=$2 AND closed_at IS NULL),
            (SELECT count(*) FROM checklist.human_requests
             WHERE project_id=$1 AND task_id=$2 AND state='pending'),
            (SELECT count(*) FROM checklist.handoffs
             WHERE project_id=$1 AND task_id=$2 AND state='offered'),
            (SELECT count(*) FROM checklist.reviews
             WHERE project_id=$1 AND task_id=$2)",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(pool)
    .await
    .expect("retirement counts");
    assert_eq!(counts, (0, 0, 0, 1), "task {task} counts mismatch: {counts:?}");
}

async fn verify_bulk_preview_and_atomic_conflict(env: &Pass35Env, mcp_a: &mut Mcp) {
    let t1_rev = current_revision(env, mcp_a, T1).await;
    let t4_rev = current_revision(env, mcp_a, T4).await;
    let tasks = json!([
        {"task_id": T2, "expected_revision": 1},
        {"task_id": T3, "expected_revision": 1},
        {"task_id": T4, "expected_revision": t4_rev},
        {"task_id": T1, "expected_revision": t1_rev},
    ]);
    let changes = json!({"kind": "status", "action": "cancel", "reason": "Bulk retire"});

    let started = Instant::now();
    let preview = env.call_ok(mcp_a, "task_bulk_edit", json!({"project_id": PROJECT, "preview": true, "tasks": tasks, "changes": changes})).await;
    assert!(started.elapsed() < Duration::from_secs(3), "preview too slow");
    let rows = preview["data"]["rows"].as_array().expect("preview rows");
    assert_eq!(rows[0]["eligible"], true, "T2 with null active_verification_request_id: {preview}");
    assert_eq!(rows[1]["eligible"], true, "T3 with null active_verification_request_id: {preview}");
    assert_claim_conflict_row(&rows[2], 2);

    let conflict = env.call_err(mcp_a, "task_bulk_edit", json!({"project_id": PROJECT, "preview": false, "tasks": tasks, "changes": changes})).await;
    assert_eq!(conflict["error"]["code"], "BULK_CONFLICT", "{conflict}");
    let bad_rows = conflict["error"]["details"]["rows"].as_array().expect("conflict rows");
    assert_claim_conflict_row(&bad_rows[2], 2);

    assert_bulk_conflict_kept_state(&env.fixture.pool).await;
}

async fn assert_bulk_conflict_kept_state(pool: &PgPool) {
    let (t2_st, t3_st, t4_att): (String, String, Option<String>) = sqlx::query_as(
        "SELECT
            (SELECT status_id FROM checklist.tickets WHERE project_id=$1 AND id=$2),
            (SELECT status_id FROM checklist.tickets WHERE project_id=$1 AND id=$3),
            (SELECT active_attempt_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$4)",
    )
    .bind(PROJECT).bind(T2).bind(T3).bind(T4)
    .fetch_one(pool).await.expect("atomic check");
    assert_eq!(t2_st, "blocked");
    assert_eq!(t3_st, "queued");
    assert!(t4_att.is_some(), "active claim must stay intact");
}

fn assert_claim_conflict_row(row: &Value, expected_idx: usize) {
    assert_eq!(row["eligible"], false, "{row}");
    assert_eq!(row["row"], expected_idx, "{row}");
    assert_eq!(row["code"], "CLAIM_CONFLICT", "{row}");
    assert!(row["reason"].as_str().is_some_and(|s| !s.is_empty()), "{row}");
    assert!(row["next_step"].as_str().is_some_and(|s| !s.is_empty()), "{row}");
}

async fn verify_bulk_cancel_and_undo_restores_blocked(env: &Pass35Env, mcp_a: &mut Mcp) {
    let applied = env.call_ok(mcp_a, "task_bulk_edit", json!({
        "project_id": PROJECT, "preview": false,
        "tasks": [{"task_id": T2, "expected_revision": 1}, {"task_id": T3, "expected_revision": 1}],
        "changes": {"kind": "status", "action": "cancel", "reason": "Bulk retire eligible"}
    })).await;
    assert_eq!(applied["command_outcome"], "succeeded", "{applied}");
    let orig_cmd = applied["command_id"].as_str().expect("bulk command_id").to_owned();
    let t2_after = applied["data"]["rows"][0]["after_revision"].as_i64().expect("t2 after rev");
    assert_open_actions_dismissed_and_reviews_kept(&env.fixture.pool, T2).await;
    assert_open_actions_dismissed_and_reviews_kept(&env.fixture.pool, T3).await;

    let undone = env.call_ok(mcp_a, "task_bulk_undo", json!({
        "project_id": PROJECT, "original_command_id": orig_cmd, "preview": false,
        "tasks": [{"task_id": T2, "expected_revision": t2_after}], "reason": "Restore blocked ticket"
    })).await;
    assert_eq!(undone["command_outcome"], "succeeded", "{undone}");
    let t2 = env.call_ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": T2})).await;
    assert_eq!(t2["status_id"], "blocked", "{t2}");
    assert_eq!(t2["current_manifest_id"], format!("{T2}-mf"), "{t2}");
}

async fn verify_triage_trash_and_restore_consistency(env: &Pass35Env, mcp_a: &mut Mcp) {
    let (tr_act, tr_arch, tr_mix) = seed_triage_trash_fixture(env, mcp_a).await;
    archive_and_trash_triage_tickets(env, mcp_a, &tr_arch).await;

    let trashed_ids = ["cl588-tr-act", "cl588-tr-legacy", "cl588-tr-arch", "cl588-tr-mix"];
    assert_zero_phantom_members(env, mcp_a, (&tr_act, &tr_arch, &tr_mix), &trashed_ids).await;

    archive_task(env, mcp_a, "cl588-tr-mix", "restore").await;
    let restored = env.call_ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": "cl588-tr-mix"})).await;
    assert_eq!(restored["trashed"], false, "{restored}");
    assert_zero_phantom_members(env, mcp_a, (&tr_act, &tr_arch, &tr_mix), &trashed_ids).await;
}

async fn seed_triage_trash_fixture(env: &Pass35Env, mcp_a: &mut Mcp) -> (String, String, String) {
    let tr_act = create_triage(env, mcp_a, "Active trash triage").await;
    let tr_arch = create_triage(env, mcp_a, "Archived trash triage").await;
    let tr_mix = create_triage(env, mcp_a, "Mixed trash triage").await;
    let acc = json!({"acceptance": ["Trash check"], "acceptance_revision": 1});
    let specs = [
        ("cl588-tr-act", "P35A-210", tr_act.as_str()),
        ("cl588-tr-legacy", "P35A-211", tr_act.as_str()),
        ("cl588-tr-arch", "P35A-212", tr_arch.as_str()),
        ("cl588-tr-keep", "P35A-213", tr_mix.as_str()),
        ("cl588-tr-mix", "P35A-214", tr_mix.as_str()),
    ];
    for (id, key, triage_id) in specs {
        env.seed_task(PROJECT, id, key, "queued", acc.clone()).await;
        add_member(env, mcp_a, triage_id, id).await;
    }
    (tr_act, tr_arch, tr_mix)
}

async fn archive_and_trash_triage_tickets(env: &Pass35Env, mcp_a: &mut Mcp, tr_arch: &str) {
    let arch_rev = triage_revision(env, mcp_a, tr_arch).await;
    env.call_ok(mcp_a, "triage_edit", json!({"project_id": PROJECT, "triage_id": tr_arch, "archived": true, "expected_revision": arch_rev})).await;
    sqlx::query("UPDATE checklist.tickets SET trashed=true WHERE project_id=$1 AND id='cl588-tr-legacy'")
        .bind(PROJECT).execute(&env.fixture.pool).await.expect("pre-fix trashed ticket");
    for tid in ["cl588-tr-act", "cl588-tr-arch", "cl588-tr-mix"] {
        archive_task(env, mcp_a, tid, "trash").await;
    }
}

async fn archive_task(env: &Pass35Env, mcp_a: &mut Mcp, task_id: &str, action: &str) {
    let rev = current_revision(env, mcp_a, task_id).await;
    env.call_ok(mcp_a, "task_archive", json!({"project_id": PROJECT, "task_id": task_id, "action": action, "expected_revision": rev})).await;
}

async fn assert_zero_phantom_members(
    env: &Pass35Env,
    mcp_a: &mut Mcp,
    triages: (&str, &str, &str),
    excluded: &[&str],
) {
    for (tid, expected) in [(triages.0, 0_u64), (triages.1, 0_u64), (triages.2, 1_u64)] {
        assert_triage_mcp_counts(env, mcp_a, tid, expected, excluded).await;
    }
    assert_owner_board_triage_counts(env, triages).await;
}

async fn assert_triage_mcp_counts(
    env: &Pass35Env,
    mcp_a: &mut Mcp,
    tid: &str,
    expected: u64,
    excluded: &[&str],
) {
    let listed = env
        .call_ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": tid, "include_archived": true, "detail_level": "full"}))
        .await;
    assert_eq!(listed["groups"][0]["member_count"], expected, "triage_list {tid}: {listed}");
    let ov = env.call_ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": tid})).await;
    assert_eq!(ov["summary"]["total_members"], expected, "triage_overview {tid}: {ov}");
    let out = env.call_ok(mcp_a, "triage_outcome", json!({"project_id": PROJECT, "triage_id": tid})).await;
    let out_str = out["buckets"].to_string();
    for phantom in excluded {
        assert!(!out_str.contains(phantom), "phantom {phantom} in triage_outcome {tid}: {out}");
    }
}

async fn assert_owner_board_triage_counts(env: &Pass35Env, (tr_act, tr_arch, tr_mix): (&str, &str, &str)) {
    let view = json!({"view":{"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"none","order_by":"manual"}});
    let filter = checklist_domain::identity::encode_secret(
        &checklist_domain::media_authoring::canonical_query_filter(&view).expect("filter"),
    );
    let path = format!("/v1/projects/{PROJECT}/tickets?filter={filter}");
    let (status, board) = env.http_get(&env.fixture.owner, &path).await;
    assert_eq!(status, StatusCode::OK, "{board}");
    let triages = board["data"]["tickets_page"]["triages"]
        .as_array()
        .or_else(|| board["tickets_page"]["triages"].as_array())
        .unwrap_or_else(|| panic!("owner board triages missing: {board}"));
    for g in triages {
        assert_board_triage_row(g, (tr_act, tr_arch, tr_mix));
    }
}

fn assert_board_triage_row(g: &Value, (tr_act, tr_arch, tr_mix): (&str, &str, &str)) {
    let Some(gid) = g["id"].as_str() else {
        return;
    };
    if gid == tr_act || gid == tr_arch {
        assert_eq!(g["member_count"], 0, "owner board phantom count: {g}");
    }
    if gid == tr_mix {
        assert_eq!(g["member_count"], 1, "owner board mixed count: {g}");
    }
}

async fn create_triage(env: &Pass35Env, mcp_a: &mut Mcp, name: &str) -> String {
    let created = env.call_ok(mcp_a, "triage_create", json!({"project_id": PROJECT, "name": name})).await;
    created["data"]["id"].as_str().expect("triage id").to_owned()
}

async fn triage_revision(env: &Pass35Env, mcp_a: &mut Mcp, triage_id: &str) -> i64 {
    let listed = env
        .call_ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": triage_id, "include_archived": true}))
        .await;
    listed["groups"][0]["revision"].as_i64().expect("triage rev")
}

async fn current_revision(env: &Pass35Env, mcp_a: &mut Mcp, task_id: &str) -> i64 {
    let t = env.call_ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": task_id})).await;
    t["revision"].as_i64().expect("task rev")
}

async fn add_member(env: &Pass35Env, mcp_a: &mut Mcp, triage_id: &str, task_id: &str) {
    let tr_rev = triage_revision(env, mcp_a, triage_id).await;
    let task_rev = current_revision(env, mcp_a, task_id).await;
    env.call_ok(
        mcp_a,
        "group_membership",
        json!({
            "project_id": PROJECT, "group_id": triage_id, "task_id": task_id,
            "action": "add", "expected_revision": tr_rev, "expected_task_revision": task_rev
        }),
    )
    .await;
}
