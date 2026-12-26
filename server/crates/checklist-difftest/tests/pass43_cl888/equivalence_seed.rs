//! Seeds a multi-ticket fixture exercising all 21 reference kinds checked by
//! closed-ticket purge scanning (CL-888).

use super::equivalence_seed_refs::{
    seed_protected_tickets, seed_purgable_refs_and_objects_ticket, seed_safety_blocked_tickets,
};
use super::fixture::{
    AGED_HOURS, CommandSeed, insert_command, insert_corrupt_payload, insert_event, insert_payload,
    seed_note, seed_ticket_at,
};
use super::identity_fixture::{OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT};
use super::oracle::OracleTicketSpec;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) struct SeededUniverse {
    pub(crate) tickets: Vec<OracleTicketSpec>,
    pub(crate) command_ids: Vec<String>,
    pub(crate) op_ids: Vec<Uuid>,
    pub(crate) snap_ids: Vec<Uuid>,
    pub(crate) object_ids: Vec<Uuid>,
}

pub(crate) async fn seed_all_21_reference_kinds(pool: &PgPool) -> SeededUniverse {
    seed_ticket_at(pool, OTHER_PROJECT, "foreign-holder", "OTH-1", "st-open", 0).await;
    seed_ticket_at(pool, PROJECT, "live-holder", "CL-LIVE", "st-open", 0).await;

    let mut u = SeededUniverse {
        tickets: Vec::new(),
        command_ids: Vec::new(),
        op_ids: Vec::new(),
        snap_ids: Vec::new(),
        object_ids: Vec::new(),
    };
    seed_purgable_commands_ticket(pool, &mut u).await;
    seed_purgable_refs_and_objects_ticket(pool, &mut u).await;
    seed_protected_tickets(pool, &mut u).await;
    seed_safety_blocked_tickets(pool, &mut u).await;
    u
}

/// Ticket 1 (`t-cmd`): exercises inline string/key/unicode/substring, detached
/// string/key/corrupt, scope (operation_error, import_preview, >4MiB),
/// operations.intent, query_snapshots, and event history.
async fn seed_purgable_commands_ticket(pool: &PgPool, u: &mut SeededUniverse) {
    let tid = "t-01-cmd";
    let nid = "n-01-cmd";
    seed_ticket_at(pool, PROJECT, tid, "CL-8881", "st-done", AGED_HOURS).await;
    seed_note(pool, PROJECT, nid, tid, "exclusive note", AGED_HOURS).await;

    seed_inline_commands(pool, tid, nid, u).await;
    seed_detached_commands(pool, tid, nid, u).await;
    seed_operr_scope(pool, u).await;
    seed_import_scope(pool, u).await;
    seed_large_receipt_scope(pool, u).await;
    seed_ops_and_snaps(pool, tid, nid, u).await;
    seed_events(pool, tid, nid).await;

    u.tickets
        .push(OracleTicketSpec::simple(tid, vec![nid.into()], None));
}

async fn seed_inline_commands(pool: &PgPool, tid: &str, nid: &str, u: &mut SeededUniverse) {
    let uni_json: serde_json::Value =
        serde_json::from_str(r#"{"nested":{"hit":"\u006e-01-cmd"}}"#).unwrap();
    for (id, proj, val) in [
        ("cmd-inline-str-same", Some(PROJECT), json!({"ref": tid})),
        (
            "cmd-inline-str-foreign",
            Some(OTHER_PROJECT),
            json!({"ref": nid}),
        ),
        ("cmd-inline-str-null", None, json!({"arr": [nid]})),
        ("cmd-inline-key-nested", Some(PROJECT), json!({nid: 42})),
        ("cmd-inline-uni-esc", Some(PROJECT), uni_json),
        (
            "cmd-inline-sub-keep",
            Some(PROJECT),
            json!({"text": format!("prefix-{nid}-suffix")}),
        ),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id,
                project: proj,
                method: "task_get",
                receipt_kind: "command",
                state: "succeeded",
                result: Some(val),
                payload: None,
                protected: false,
                digest: "d-inline",
            },
        )
        .await;
        u.command_ids.push(id.into());
    }
}

async fn seed_detached_commands(pool: &PgPool, tid: &str, nid: &str, u: &mut SeededUniverse) {
    let p_str = insert_payload(pool, format!(r#"{{"deep":["{nid}"]}}"#).as_bytes()).await;
    let p_key = insert_payload(pool, format!(r#"{{"{tid}":true}}"#).as_bytes()).await;
    let p_bad = insert_corrupt_payload(pool, "bad_sha").await;
    let p_miss = insert_corrupt_payload(pool, "missing_part").await;
    let p_json = insert_corrupt_payload(pool, "invalid_json").await;
    for (id, pid) in [
        ("cmd-det-str-1", p_str),
        ("cmd-det-key-1", p_key),
        ("cmd-det-corrupt-sha", p_bad),
        ("cmd-det-corrupt-part", p_miss),
        ("cmd-det-corrupt-json", p_json),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id,
                project: Some(OTHER_PROJECT),
                method: "task_get",
                receipt_kind: "command",
                state: "succeeded",
                result: None,
                payload: Some(pid),
                protected: false,
                digest: "d-det",
            },
        )
        .await;
        u.command_ids.push(id.into());
    }
}

async fn seed_operr_scope(pool: &PgPool, u: &mut SeededUniverse) {
    let inc = Uuid::new_v4();
    for (cid, proj, scope) in [
        ("cmd-scope-operr-same", PROJECT, "project"),
        ("cmd-scope-operr-store", OTHER_PROJECT, "store"),
        ("cmd-scope-operr-foreign", OTHER_PROJECT, "project"),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id: cid,
                project: Some(proj),
                method: "task_purge",
                receipt_kind: "operation_error",
                state: "failed",
                result: Some(json!({"code": "ERR"})),
                payload: None,
                protected: false,
                digest: "d-operr",
            },
        )
        .await;
        let op_cmd = format!("op-{cid}");
        insert_command(
            pool,
            CommandSeed {
                id: &op_cmd,
                project: Some(proj),
                method: "task_purge",
                receipt_kind: "command",
                state: "expired",
                result: None,
                payload: None,
                protected: false,
                digest: "d-operr",
            },
        )
        .await;
        sqlx::query(
            "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
                 incarnation,intent_digest,state,removal_scope,error_command_id,created_at,terminal_at)
             VALUES ($1,$2,$3,$4,'task_purge',1,$5,sha256('d-operr'::bytea),'failed',$6,$7,
                     clock_timestamp(),clock_timestamp())",
        )
        .bind(Uuid::new_v4()).bind(OWNER_PRINCIPAL).bind(&op_cmd).bind(proj)
        .bind(inc).bind(scope).bind(cid).execute(pool).await.unwrap();
        u.command_ids.push(cid.into());
    }
}

async fn seed_import_scope(pool: &PgPool, u: &mut SeededUniverse) {
    let inc = Uuid::new_v4();
    for (cid, proj, scope) in [
        ("cmd-scope-imp-same", PROJECT, "project"),
        ("cmd-scope-imp-foreign", OTHER_PROJECT, "project"),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id: cid,
                project: Some(proj),
                method: "import_preview",
                receipt_kind: "command",
                state: "succeeded",
                result: Some(json!({"ok": true})),
                payload: None,
                protected: false,
                digest: "d-imp",
            },
        )
        .await;
        sqlx::query(
            "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
                 incarnation,intent_digest,state,removal_scope,created_at,terminal_at)
             VALUES ($1,$2,$3,$4,'import_preview',1,$5,sha256('d-imp'::bytea),'succeeded',$6,
                     clock_timestamp(),clock_timestamp())",
        )
        .bind(Uuid::new_v4())
        .bind(OWNER_PRINCIPAL)
        .bind(cid)
        .bind(proj)
        .bind(inc)
        .bind(scope)
        .execute(pool)
        .await
        .unwrap();
        u.command_ids.push(cid.into());
    }
}

async fn seed_large_receipt_scope(pool: &PgPool, u: &mut SeededUniverse) {
    let inc = Uuid::new_v4();
    let big = format!(r#"{{"pad":"{}"}}"#, "x".repeat(4 * 1024 * 1024 + 64));
    let big_same = insert_payload(pool, big.as_bytes()).await;
    let big_for = insert_payload(pool, big.as_bytes()).await;
    let small_same = insert_payload(pool, br#"{"pad":"small"}"#).await;
    for (cid, proj, pid) in [
        ("cmd-scope-large-same", PROJECT, big_same),
        ("cmd-scope-large-foreign", OTHER_PROJECT, big_for),
        ("cmd-scope-small-keep", PROJECT, small_same),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id: cid,
                project: Some(proj),
                method: "export_project",
                receipt_kind: "command",
                state: "succeeded",
                result: None,
                payload: Some(pid),
                protected: false,
                digest: "d-big",
            },
        )
        .await;
        sqlx::query(
            "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
                 incarnation,intent_digest,state,removal_scope,created_at,terminal_at)
             VALUES ($1,$2,$3,$4,'export_project',1,$5,sha256('d-big'::bytea),'succeeded','project',
                     clock_timestamp(),clock_timestamp())",
        )
        .bind(Uuid::new_v4())
        .bind(OWNER_PRINCIPAL)
        .bind(cid)
        .bind(proj)
        .bind(inc)
        .execute(pool)
        .await
        .unwrap();
        u.command_ids.push(cid.into());
    }
}

/// 13. operations.intent & intent_payload_id, 14. query_snapshots.
async fn seed_ops_and_snaps(pool: &PgPool, tid: &str, nid: &str, u: &mut SeededUniverse) {
    let inc = Uuid::new_v4();
    let (op_preview, op_term) = (Uuid::new_v4(), Uuid::new_v4());
    let op_payload = insert_payload(pool, format!(r#"{{"note":"{nid}"}}"#).as_bytes()).await;
    for (cid, method, state, d) in [
        (
            "op-running-preview",
            "task_purge_preview",
            "accepted",
            "d-prev",
        ),
        ("op-term-payload", "task_purge", "expired", "d-term"),
    ] {
        insert_command(
            pool,
            CommandSeed {
                id: cid,
                project: Some(PROJECT),
                method,
                receipt_kind: "command",
                state,
                result: None,
                payload: None,
                protected: false,
                digest: d,
            },
        )
        .await;
    }
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
             incarnation,intent_digest,state,removal_scope,intent,created_at)
         VALUES ($1,$2,'op-running-preview',$3,'task_purge_preview',1,$4,sha256('d-prev'::bytea),'running','project',$5,clock_timestamp())",
    )
    .bind(op_preview).bind(OWNER_PRINCIPAL).bind(PROJECT).bind(inc)
    .bind(json!({"task_id": tid})).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
             incarnation,intent_digest,state,removal_scope,intent_payload_id,created_at,terminal_at)
         VALUES ($1,$2,'op-term-payload',$3,'task_purge',1,$4,sha256('d-term'::bytea),'succeeded','project',$5,
                 clock_timestamp(),clock_timestamp())",
    )
    .bind(op_term).bind(OWNER_PRINCIPAL).bind(PROJECT).bind(inc)
    .bind(op_payload).execute(pool).await.unwrap();
    u.op_ids.extend([op_preview, op_term]);

    let (snap_hit, snap_keep) = (Uuid::new_v4(), Uuid::new_v4());
    let sp_hit = insert_payload(pool, format!(r#"{{"row":"{nid}"}}"#).as_bytes()).await;
    let sp_keep = insert_payload(pool, br#"{"row":"unrelated"}"#).await;
    for (sid, pid) in [(snap_hit, sp_hit), (snap_keep, sp_keep)] {
        sqlx::query(
            "INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
             VALUES ($1,sha256('s1'::bytea),sha256('q1'::bytea),clock_timestamp()+interval '30 minutes',$2)",
        )
        .bind(sid).bind(pid).execute(pool).await.unwrap();
    }
    u.snap_ids.extend([snap_hit, snap_keep]);
}

/// 20. Event history: entity_id, indexed payload, oversized payload, foreign project (survives).
async fn seed_events(pool: &PgPool, tid: &str, nid: &str) {
    insert_event(pool, PROJECT, Some(tid), json!({"k": "entity"})).await;
    insert_event(pool, PROJECT, None, json!({"nested": [nid]})).await;
    insert_event(
        pool,
        PROJECT,
        None,
        json!({"pad": "z".repeat(2_000_100), "ref": tid}),
    )
    .await;
    insert_event(pool, OTHER_PROJECT, Some(tid), json!({"ref": nid})).await;
}
