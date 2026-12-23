//! CL-782: every production reader of the Epic reference index, run as shipped (the SQL
//! files and functions the store crates execute) under the reader layout the gate selects,
//! over the oracle's probes. Two runs on one store must give the same answers.
use crate::oracle::exec;
use sqlx::PgPool;

const DELETE_PROOF: &str =
    include_str!("../../../checklist-store-projects/src/epics/delete_proof.sql");
const HISTORY: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/history_candidates.sql");
const PURGE: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/purge_edges.sql");
const MEDIA: &str =
    include_str!("../../../checklist-store-media-decisions/src/engine/deletion_edges.sql");
const CANDIDATE: &str =
    include_str!("../../../checklist-store-operations/src/maintenance/clear_candidate.sql");
const SCHEDULE: &str = include_str!("../../../checklist-object-recovery/src/cleanup/schedule.sql");
/// `bytes/inventory.rs` OBJECTS_ALL, reduced to each object's key and reason.
const OBJECTS: &str = concat!(
    "SELECT x.object_key || ':' || coalesce(x.reason, '-') FROM (",
    "WITH target_objects AS NOT MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
    ) ",
    include_str!("../../../checklist-store-retention/src/retention_records/objects.sql"),
    ") x ORDER BY 1"
);
const REASONS: &str = "SELECT o.display_name || ':' ||
    coalesce(checklist.clear_object_reason_v2(o, statement_timestamp()), '-')
    FROM checklist.objects o WHERE o.project_id = 'proj-a' AND o.bucket_role = 'managed' ORDER BY 1";
const MANIFEST: &str = "SELECT string_agg(i->>'display_name' || ':' || coalesce(i->>'reason', '-')
    || ':' || (i->>'state'), ',' ORDER BY i->>'display_name')
    FROM checklist.clear_schedules s CROSS JOIN LATERAL jsonb_array_elements(s.manifest) i WHERE s.id = $1";
/// Both lookup directions of the gated relations for every target and source either layout holds.
const RELATIONS: &str = r#"SELECT md5(string_agg(line, ';' ORDER BY line COLLATE "C")) FROM (
    SELECT 'to ' || t || '=' || coalesce((SELECT string_agg(coalesce(r.source_project_id, '~') || '|'
        || r.source_kind || '|' || r.source_id, ',' ORDER BY coalesce(r.source_project_id, '~') COLLATE "C",
        r.source_kind COLLATE "C", r.source_id COLLATE "C") FROM checklist.epic_refs_to(t) r), '') AS line
    FROM (SELECT target::text AS t FROM checklist.epic_incoming_refs
          UNION SELECT target::text FROM checklist.epic_ref_targets UNION SELECT 'absent-target') targets
    UNION ALL
    SELECT 'from ' || coalesce(p, '~') || '|' || k || '|' || s || '=' || coalesce((SELECT string_agg(t, ','
        ORDER BY t COLLATE "C") FROM checklist.epic_refs_from(k, s, p) t), '')
    FROM (SELECT source_project_id::text AS p, source_kind::text AS k, source_id::text AS s
          FROM checklist.epic_incoming_refs
          UNION SELECT source_project_id::text, source_kind::text, source_id::text FROM checklist.epic_ref_sources) sources
) lines"#;

type Probe = (Option<String>, Vec<String>);

/// Point readers at `layout` through the operator gate and check that they follow it.
pub(crate) async fn set_readers(pool: &PgPool, layout: &str) {
    exec(
        pool,
        &format!("SELECT checklist.epic_ref_set_readers('{layout}')"),
    )
    .await;
    let reads_l3: bool = sqlx::query_scalar("SELECT checklist.epic_ref_reads_l3()")
        .fetch_one(pool)
        .await
        .expect("reader gate");
    assert_eq!(reads_l3, layout == "l3", "readers must follow the gate");
}

/// Every reader's answers under the layout the gate currently selects, one line each.
pub(crate) async fn answers(pool: &PgPool) -> Vec<String> {
    // Every third probe: about 1,000 single targets in each scope and whole-source key sets.
    let probes: Vec<Probe> =
        sqlx::query_as("SELECT project, keys FROM refproto.probes WHERE id % 3 = 0 ORDER BY id")
            .fetch_all(pool)
            .await
            .expect("probes");
    let mut out = Vec::with_capacity(probes.len() * 4 + 16);
    for (index, probe) in probes.iter().enumerate() {
        out.push(format!(
            "{index} proof {:?}",
            delete_proof(pool, probe).await
        ));
        out.push(format!("{index} purge {:?}", purge(pool, &probe.1).await));
        if let Some(project) = &probe.0 {
            out.push(format!(
                "{index} history {:?}",
                history(pool, project, &probe.1).await
            ));
            out.push(format!(
                "{index} media {:?}",
                media(pool, project, &probe.1).await
            ));
        }
    }
    out.extend(object_answers(pool).await);
    let relations: String = sqlx::query_scalar(RELATIONS)
        .fetch_one(pool)
        .await
        .expect("relations");
    out.push(format!("relations {relations}"));
    out
}

async fn delete_proof(pool: &PgPool, (project, keys): &Probe) -> (bool, bool) {
    sqlx::query_as(DELETE_PROOF)
        .bind(project)
        .bind(&keys[0])
        .bind(keys)
        .bind(&keys[1..])
        .fetch_one(pool)
        .await
        .expect("Epic deletion proof")
}

async fn purge(pool: &PgPool, keys: &[String]) -> Vec<(String, Option<String>, String)> {
    let mut edges: Vec<(String, Option<String>, String)> = sqlx::query_as(PURGE)
        .bind(keys)
        .bind(10_000_i64)
        .fetch_all(pool)
        .await
        .expect("purge edges");
    edges.sort();
    edges
}

async fn history(pool: &PgPool, project: &str, keys: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = sqlx::query_scalar(HISTORY)
        .bind(project)
        .bind(keys)
        .bind(10_000_i64)
        .fetch_all(pool)
        .await
        .expect("history candidates");
    ids.sort();
    ids
}

async fn media(pool: &PgPool, project: &str, keys: &[String]) -> Option<(String, String)> {
    let none: &[String] = &[];
    sqlx::query_as(MEDIA)
        .bind(project)
        .bind(keys)
        .bind(none)
        .bind(none)
        .bind(none)
        .bind(None::<Vec<String>>)
        .bind(None::<String>)
        .fetch_optional(pool)
        .await
        .expect("media deletion edges")
}

/// The object cleanup readers on the objects fixture: the retention inventory per ticket,
/// clear_object_reason_v2 per object, the automatic candidate walk and a frozen schedule.
async fn object_answers(pool: &PgPool) -> Vec<String> {
    let none: &[String] = &[];
    let mut out = Vec::new();
    for ticket in ["t-closed", "t-held"] {
        let rows: Vec<String> = sqlx::query_scalar(OBJECTS)
            .bind("proj-a")
            .bind(ticket)
            .bind(false)
            .bind(none)
            .bind(1_000_i64)
            .bind(None::<uuid::Uuid>)
            .bind(none)
            .fetch_all(pool)
            .await
            .expect("retention inventory");
        out.push(format!("inventory {ticket} {rows:?}"));
    }
    let reasons: Vec<String> = sqlx::query_scalar(REASONS)
        .fetch_all(pool)
        .await
        .expect("clear_object_reason_v2");
    out.push(format!("reasons {reasons:?}"));
    for after in [None, Some("t-closed")] {
        let picked: Option<(String, String, time::OffsetDateTime)> = sqlx::query_as(CANDIDATE)
            .bind(after.map(|_| "proj-a"))
            .bind(after)
            .fetch_optional(pool)
            .await
            .expect("clear candidate");
        out.push(format!(
            "candidate {after:?} {:?}",
            picked.map(|p| (p.0, p.1))
        ));
    }
    out.push(format!("schedule {:?}", schedule(pool).await));
    out
}

/// A cleanup schedule frozen and read back in a transaction that is rolled back.
async fn schedule(pool: &PgPool) -> Option<String> {
    let mut tx = pool.begin().await.expect("schedule transaction");
    let id = uuid::Uuid::new_v4();
    let digest = [7_u8; 32];
    sqlx::query(SCHEDULE)
        .bind(id)
        .bind("proj-a")
        .bind(digest.as_slice())
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<time::OffsetDateTime>)
        .bind(digest.as_slice())
        .execute(&mut *tx)
        .await
        .expect("freeze schedule");
    let manifest = sqlx::query_scalar(MANIFEST)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .expect("schedule manifest");
    tx.rollback().await.expect("roll back schedule");
    manifest
}
