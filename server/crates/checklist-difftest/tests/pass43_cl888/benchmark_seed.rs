//! Production-shape fixture seeder for the CL-888 before/after benchmark.

use super::fixture::{
    AGED_HOURS, CommandSeed, insert_command, insert_payload, seed_note, seed_sweep_at_project,
    seed_ticket_at,
};
use super::identity_fixture::{OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) fn bench_ticket_keys() -> Vec<Vec<String>> {
    let mut all = Vec::new();
    for i in 1..=8 {
        all.push(vec![
            format!("bench-ready-{i:02}"),
            format!("bn-ready-{i:02}"),
        ]);
    }
    all.push(vec!["bench-blk-deliv".into(), "bn-blk-deliv".into()]);
    all.push(vec!["bench-blk-review".into()]);
    all
}

pub(crate) async fn seed_production_shape(pool: &PgPool) {
    seed_due_and_trickle_tickets(pool).await;
    seed_commands(pool).await;
    seed_operations(pool).await;
    seed_detached_payloads(pool).await;
    seed_large_unproven_sources(pool).await;
    sqlx::query(
        "VACUUM ANALYZE checklist.commands, checklist.operations, checklist.payloads,
         checklist.payload_parts, checklist.tickets, checklist.messages, checklist.workflow_records,
         checklist.epic_unproven_sources, checklist.storage_jobs",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_due_and_trickle_tickets(pool: &PgPool) {
    for i in 1..=8 {
        let tid = format!("bench-ready-{i:02}");
        let nid = format!("bn-ready-{i:02}");
        seed_ticket_at(
            pool,
            PROJECT,
            &tid,
            &format!("BN-{i}"),
            "st-done",
            AGED_HOURS,
        )
        .await;
        seed_note(pool, PROJECT, &nid, &tid, "bench note", AGED_HOURS).await;
        for m in 1..=3 {
            insert_command(
                pool,
                CommandSeed {
                    id: &format!("match-{i:02}-{m}"),
                    project: Some(PROJECT),
                    method: "task_get",
                    receipt_kind: "command",
                    state: "succeeded",
                    result: Some(json!({"task_id": tid, "note_id": nid, "seq": m})),
                    payload: None,
                    protected: false,
                    digest: "d-match",
                },
            )
            .await;
        }
    }
    seed_blocked_bench_tickets(pool).await;
    for i in 1..=4 {
        let tid = format!("bench-trickle-{i:02}");
        let nid = format!("bn-trickle-{i:02}");
        seed_ticket_at(pool, PROJECT, &tid, &format!("TR-{i}"), "st-done", 70).await;
        seed_note(pool, PROJECT, &nid, &tid, "trickle note", 70).await;
        insert_command(
            pool,
            CommandSeed {
                id: &format!("match-trickle-{i:02}"),
                project: Some(PROJECT),
                method: "task_get",
                receipt_kind: "command",
                state: "succeeded",
                result: Some(json!({"task_id": tid})),
                payload: None,
                protected: false,
                digest: "d-tr",
            },
        )
        .await;
    }
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn seed_blocked_bench_tickets(pool: &PgPool) {
    seed_ticket_at(
        pool,
        PROJECT,
        "bench-blk-deliv",
        "BN-9",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_note(
        pool,
        PROJECT,
        "bn-blk-deliv",
        "bench-blk-deliv",
        "msg",
        AGED_HOURS,
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,external_outcome,created_at)
         VALUES ($1,'bench-del-unk',1,'bn-blk-deliv','sess-bench',1,'queued','unknown',
                 clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    seed_ticket_at(
        pool,
        PROJECT,
        "bench-blk-review",
        "BN-10",
        "st-done",
        AGED_HOURS,
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES ($1,'bench-man-blk',1,'bench-blk-review',sha256('bm'::bytea),1,clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES ($1,'bench-rr-blk',1,'bench-blk-review','bench-man-blk','review','queued',
                 clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_commands(pool: &PgPool) {
    let pad = "a".repeat(1_550);
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,receipt_kind,semantic_committed,protected_refcount)
         SELECT $1, format('cmd-term-%06s', n), $2, 'task_get', sha256('t'::bytea), 't', 'succeeded',
                jsonb_build_object('ticket', format('other-%s', n), 'summary', $3, 'nested', jsonb_build_object('k', n)),
                'command', true, CASE WHEN n <= 11 THEN 1 ELSE 0 END
         FROM generate_series(1, 62750) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(PROJECT)
    .bind(&pad)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,receipt_kind,semantic_committed)
         SELECT $1, format('cmd-exp-%06s', n), $2, 'task_get', sha256('e'::bytea), 'e',
                CASE WHEN n <= 77500 THEN 'expired' ELSE 'accepted' END, NULL, 'command', n <= 77500
         FROM generate_series(1, 81500) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_operations(pool: &PgPool) {
    let inc = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,receipt_kind,semantic_committed)
         SELECT $1, format('cmd-operr-%03s', n), $2, 'task_purge', sha256('oe'::bytea), 'oe',
                'failed', jsonb_build_object('code', 'ERR', 'n', n), 'operation_error', false
         FROM generate_series(1, 68) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(OTHER_PROJECT)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
             incarnation,intent_digest,state,removal_scope,error_command_id,created_at,terminal_at)
         SELECT gen_random_uuid(), $1, format('cmd-exp-%06s', n), $2, 'task_purge', 1, $3,
                sha256('op'::bytea),
                CASE WHEN n <= 68 THEN 'failed' ELSE 'succeeded' END,
                'project',
                CASE WHEN n <= 68 THEN format('cmd-operr-%03s', n) END,
                clock_timestamp(), clock_timestamp()
         FROM generate_series(1, 43000) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(OTHER_PROJECT)
    .bind(inc)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_detached_payloads(pool: &PgPool) {
    let chunk_a = format!(r#"{{"kind":"detached","pad":"{}"#, "p".repeat(250_000));
    let chunk_b = format!(r#"{}","tail":"ok"}}"#, "q".repeat(250_000));
    let full_unrelated = format!("{chunk_a}{chunk_b}");
    let total_bytes = full_unrelated.len() as i64;
    let sha_unrelated = ring::digest::digest(&ring::digest::SHA256, full_unrelated.as_bytes());
    let mut pids = Vec::with_capacity(650);
    for i in 1..=650_i32 {
        if i <= 4 {
            let body = format!(
                r#"{{"task_id":"bench-ready-{i:02}","pad":"{}"}}"#,
                "m".repeat(500_000)
            );
            pids.push(insert_payload(pool, body.as_bytes()).await);
        } else {
            pids.push(Uuid::new_v4());
        }
    }
    let bulk_ids = &pids[4..];
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
         SELECT id, $2, $3, 2 FROM unnest($1::uuid[]) AS id",
    )
    .bind(bulk_ids)
    .bind(total_bytes)
    .bind(sha_unrelated.as_ref())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT id, 0, $2 FROM unnest($1::uuid[]) AS id
         UNION ALL
         SELECT id, 1, $3 FROM unnest($1::uuid[]) AS id",
    )
    .bind(bulk_ids)
    .bind(chunk_a.as_bytes())
    .bind(chunk_b.as_bytes())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,payload_id,receipt_kind,semantic_committed)
         SELECT $1, format('cmd-pay-%04s', ord), $2, 'task_get', sha256('p'::bytea), 'p',
                'succeeded', pid, 'command', true
         FROM unnest($3::uuid[]) WITH ORDINALITY AS u(pid, ord)",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(OTHER_PROJECT)
    .bind(&pids)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_large_unproven_sources(pool: &PgPool) {
    let body = format!(r#"{{"pad":"{}"}}"#, "u".repeat(2_100_000));
    for i in 1..=4 {
        let pid = insert_payload(pool, body.as_bytes()).await;
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details,payload_id)
             VALUES ($1,$2,'checkpoint',1,'{}',$3)",
        )
        .bind(format!("bench-large-wf-{i}"))
        .bind(OTHER_PROJECT)
        .bind(pid)
        .execute(pool)
        .await
        .unwrap();
    }
}
