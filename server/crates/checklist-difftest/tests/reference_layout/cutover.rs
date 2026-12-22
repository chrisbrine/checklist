//! CL-782 phase B: every reader switches from `epic_incoming_refs` (L0) to L3 only through
//! the validated gate, gives the same answers on both layouts before and after the
//! cutover and after later writes, and returns to L0 at once on rollback, on a failing
//! validation and on a disable. A lost L3 edge shows in the readers' answers (the run reads
//! L3 for real) and in the next validation.
use crate::consumers::{answers, set_readers};
use crate::fixture::{ARBITRARY, RANDOM_CHURN, RANDOM_INSERTS, SEED};
use crate::live::{CHURN, import_proof, rebuild_and_validate, validate};
use crate::oracle::{
    assert_layouts_match, assert_live_matches, assert_rejected, count, exec, open,
};
use sqlx::PgPool;

pub(crate) const OBJECTS: &str = include_str!("objects_fixture.sql");

/// L3 loses the value edge that keeps o4 (the only object of t-held) behind the trigger's back.
const LOSE_EDGE: &str = "DELETE FROM checklist.epic_ref_edges
    WHERE target = (SELECT id FROM checklist.epic_ref_targets WHERE target = 'proj-a/obj-4')";

/// The write that drops the only reference to o1 (it becomes clearable).
const RELEASE_O1: &str = "UPDATE checklist.workflow_records SET details = '{\"keeps\":\"none\"}'
    WHERE id = 'keep-obj-1'";

const READERS: &str = "SELECT (SELECT readers FROM checklist.epic_ref_layout)
    || '/' || checklist.epic_ref_reads_l3()::text";

/// The oracle store, the objects fixture and move-import proofs, all layouts compared.
pub(crate) async fn seeded() -> PgPool {
    let pool = open().await;
    for (step, sql) in [
        ("cut-seed", SEED),
        ("cut-arbitrary", ARBITRARY),
        ("cut-random", RANDOM_INSERTS),
        ("cut-churn", RANDOM_CHURN),
        ("cut-objects", OBJECTS),
    ] {
        exec(&pool, sql).await;
        assert_layouts_match(&pool, step).await;
    }
    import_proof(&pool, ("record", "raw-cut", Some("proj-a")), &["e-1"]).await;
    import_proof(&pool, ("record", "raw-cut-null", None), &["same-id"]).await;
    pool
}

/// Lines in which two answer sets differ, for a readable failure.
fn differences(left: &[String], right: &[String]) -> Vec<String> {
    let mut out: Vec<String> = left
        .iter()
        .zip(right)
        .filter(|(a, b)| a != b)
        .map(|(a, b)| format!("l0: {a}\nl3: {b}"))
        .collect();
    if left.len() != right.len() {
        out.push(format!("lengths {} != {}", left.len(), right.len()));
    }
    out
}

fn assert_same(l0: &[String], l3: &[String], step: &str) {
    let diff = differences(l0, l3);
    assert!(
        diff.is_empty(),
        "readers differ at {step}:\n{}",
        diff.join("\n")
    );
    println!(
        "CL-782 readers step={step} answers={} identical on L0 and L3",
        l0.len()
    );
}

/// Both layouts, each through the gate, with the probes of the current store.
async fn both(pool: &PgPool, step: &str) -> Vec<String> {
    assert_live_matches(pool, step).await;
    set_readers(pool, "l0").await;
    let l0 = answers(pool).await;
    set_readers(pool, "l3").await;
    let l3 = answers(pool).await;
    assert_same(&l0, &l3, step);
    l0
}

/// The answers must decide something: foreign Epic references, history candidates, a
/// retained object and a clearable one.
fn assert_not_vacuous(answers: &[String]) {
    let has = |needle: &str| answers.iter().filter(|line| line.contains(needle)).count();
    let summary = (
        has("proof (false, true)"),
        has("history [\""),
        has("media Some"),
    );
    println!("CL-782 readers deciding answers (foreign proof, history, media) = {summary:?}");
    assert!(
        summary.0 > 50 && summary.1 > 20 && summary.2 > 5,
        "{summary:?}"
    );
    let reasons = answers.iter().find(|l| l.starts_with("reasons")).unwrap();
    for expected in [
        "obj-1:retained_reference",
        "obj-2:-",
        "obj-3:retained_reference",
        "obj-4:retained_reference",
    ] {
        assert!(reasons.contains(expected), "{reasons}");
    }
}

async fn readers(pool: &PgPool) -> String {
    sqlx::query_scalar(READERS)
        .fetch_one(pool)
        .await
        .expect("readers")
}

/// A lost L3 edge changes L3 answers; the next validation fails and sends readers back to L0.
async fn lost_edge(pool: &PgPool, l0: &[String]) {
    set_readers(pool, "l3").await;
    exec(pool, LOSE_EDGE).await;
    let lost = answers(pool).await;
    let diff = differences(l0, &lost);
    assert!(
        diff.iter()
            .any(|d| d.contains("candidate Some(\"t-closed\") Some((\"proj-a\", \"t-held\"))")),
        "the lost edge must free t-held on L3: {diff:?}"
    );
    let (failed, validated) = validate(pool).await;
    assert!(
        failed >= 1 && !validated,
        "validation must catch the lost edge"
    );
    assert_eq!(
        readers(pool).await,
        "l0/false",
        "a failing validation returns readers to L0"
    );
    assert_same(l0, &answers(pool).await, "after-failed-validation");
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l3')", "55000").await;
}

/// A rebuild restarts the L3 identities; then the readers move to L3 with identical answers.
async fn first_cutover(pool: &PgPool) {
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l3')", "55000").await;
    rebuild_and_validate(pool, "cut-backfilled").await;
    let first = count(pool, "SELECT min(id) FROM checklist.epic_ref_sources").await;
    assert_eq!(first, 1, "a rebuild restarts the L3 identities");
    assert_not_vacuous(&both(pool, "cutover").await);
}

/// Writes after the cutover, one of which releases o1; both layouts still answer alike.
async fn writes_after_cutover(pool: &PgPool) -> Vec<String> {
    for sql in CHURN {
        exec(pool, sql).await;
    }
    exec(pool, RELEASE_O1).await;
    let after = both(pool, "after-writes").await;
    assert!(
        after.iter().any(|l| l.contains("obj-1:-")),
        "o1 was released by a write"
    );
    after
}

/// After a repair the readers move to L3 again; a disable returns them to L0 at once.
async fn repair_and_disable(pool: &PgPool) {
    rebuild_and_validate(pool, "repaired").await;
    // A rebuild drops orphan dictionary strings, so the probes are drawn again here.
    let repaired = both(pool, "repaired-cutover").await;
    exec(pool, "SELECT checklist.epic_ref_l3_disable()").await;
    assert_eq!(
        readers(pool).await,
        "l0/false",
        "a disable returns readers to L0"
    );
    assert_same(&repaired, &answers(pool).await, "after-disable");
}

pub(crate) async fn readers_cut_over_and_roll_back() {
    let pool = seeded().await;
    first_cutover(&pool).await;
    let after = writes_after_cutover(&pool).await;
    lost_edge(&pool, &after).await;
    repair_and_disable(&pool).await;
}
