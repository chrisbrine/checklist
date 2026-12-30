//! CL-782 / CL-803: every production consumer runs on L3-only after epic_incoming_refs
//! retirement (including empty epic_ref_layout on fresh stores), responds to writes and a
//! negative-control lost edge, and gives identical answers after an online L0 rollback rebuild
//! and switch back to 'l0'.
use crate::consumers::{answers, set_readers};
use crate::fixture::{ARBITRARY, RANDOM_CHURN, RANDOM_INSERTS, SEED};
use crate::live::{CHURN, import_proof, rebuild_l0_and_validate};
use crate::oracle::{
    assert_layouts_match, assert_rejected, count, exec, rebuilt_l0_diff, refresh_probes,
};
use sqlx::PgPool;

pub(crate) const OBJECTS: &str = include_str!("objects_fixture.sql");

/// L3 loses the value edge that keeps o4 (the only object of t-held) behind the trigger's back.
const LOSE_EDGE: &str = "DELETE FROM checklist.epic_ref_edges
    WHERE target = (SELECT id FROM checklist.epic_ref_targets WHERE target = 'proj-a/obj-4')";

/// The write that drops the only reference to o1 (it becomes clearable).
const RELEASE_O1: &str = "UPDATE checklist.workflow_records SET details = '{\"keeps\":\"none\"}'
    WHERE id = 'keep-obj-1'";

/// The oracle store, the objects fixture and move-import proofs, cloned from a
/// process-wide PostgreSQL `TEMPLATE` database seeded and verified once.
pub(crate) async fn seeded() -> PgPool {
    crate::oracle::open_from_template("seeded", |pool| async move {
        for sql in [SEED, ARBITRARY, RANDOM_INSERTS, RANDOM_CHURN, OBJECTS] {
            exec(&pool, sql).await;
        }
        assert_layouts_match(&pool, "cut-seeded").await;
        import_proof(&pool, ("record", "raw-cut", Some("proj-a")), &["e-1"]).await;
        import_proof(&pool, ("record", "raw-cut-null", None), &["same-id"]).await;
        refresh_probes(&pool).await;
    })
    .await
}

/// Lines in which two answer sets differ, for a readable failure.
fn differences(left: &[String], right: &[String]) -> Vec<String> {
    let mut out: Vec<String> = left
        .iter()
        .zip(right)
        .filter(|(a, b)| a != b)
        .map(|(a, b)| format!("left: {a}\nright: {b}"))
        .collect();
    if left.len() != right.len() {
        out.push(format!("lengths {} != {}", left.len(), right.len()));
    }
    out
}

fn assert_same(left: &[String], right: &[String], step: &str) {
    let diff = differences(left, right);
    assert!(
        diff.is_empty(),
        "readers differ at {step}:\n{}",
        diff.join("\n")
    );
    println!(
        "CL-803 readers step={step} answers={} identical on L3 and rebuilt L0",
        left.len()
    );
}

/// Both layouts after online L0 rollback rebuild, each through the gate.
async fn both_after_rollback(pool: &PgPool, step: &str) -> Vec<String> {
    assert_eq!(rebuilt_l0_diff(pool).await, 0, "rebuilt L0 == L3 at {step}");
    refresh_probes(pool).await;
    set_readers(pool, "l3").await;
    let l3 = answers(pool).await;
    set_readers(pool, "l0").await;
    let l0 = answers(pool).await;
    assert_same(&l3, &l0, step);
    l3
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
    println!("CL-803 readers deciding answers (foreign proof, history, media) = {summary:?}");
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

/// Negative control on L3-only: losing an edge frees t-held, proving consumers read L3;
/// then restoring all removed edges returns exact original answers.
async fn negative_control_on_l3(pool: &PgPool, expected: &[String]) {
    let saved: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT e.source, e.target FROM checklist.epic_ref_edges e
         JOIN checklist.epic_ref_targets t ON t.id = e.target
         WHERE t.target = 'proj-a/obj-4'",
    )
    .fetch_all(pool)
    .await
    .expect("o4 edges");
    assert!(!saved.is_empty(), "expected at least one o4 edge");
    exec(pool, LOSE_EDGE).await;
    let lost = answers(pool).await;
    let diff = differences(expected, &lost);
    assert!(
        diff.iter()
            .any(|d| d.contains("candidate Some(\"t-closed\") Some((\"proj-a\", \"t-held\"))")),
        "the lost edge must free t-held on L3: {diff:?}"
    );
    for (source, target) in saved {
        exec(
            pool,
            &format!(
                "INSERT INTO checklist.epic_ref_edges (source, target) VALUES ({source}, {target})"
            ),
        )
        .await;
    }
    assert_same(expected, &answers(pool).await, "after-edge-restored");
}

async fn assert_l3_only_initial_state(pool: &PgPool) {
    assert_eq!(
        count(pool, "SELECT count(*) FROM checklist.epic_ref_layout").await,
        0,
        "fresh L3-only store keeps epic_ref_layout empty"
    );
    let reads_l3: bool = sqlx::query_scalar("SELECT checklist.epic_ref_reads_l3()")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(
        reads_l3,
        "L3-only store must report epic_ref_reads_l3 = true"
    );
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l0')", "55000").await;
}

async fn apply_churn_and_release_o1(pool: &PgPool) -> Vec<String> {
    for sql in CHURN {
        exec(pool, sql).await;
    }
    exec(pool, RELEASE_O1).await;
    refresh_probes(pool).await;
    let after_writes = answers(pool).await;
    assert!(
        after_writes.iter().any(|l| l.contains("obj-1:-")),
        "o1 was released by a write"
    );
    after_writes
}

pub(crate) async fn readers_cut_over_and_roll_back() {
    let pool = seeded().await;
    assert_l3_only_initial_state(&pool).await;

    let initial = answers(&pool).await;
    assert_not_vacuous(&initial);

    let after_writes = apply_churn_and_release_o1(&pool).await;
    negative_control_on_l3(&pool, &after_writes).await;

    rebuild_l0_and_validate(&pool).await;
    let rolled_back = both_after_rollback(&pool, "rollback-parity").await;
    assert_same(&after_writes, &rolled_back, "l3-only-vs-rebuilt-l0");

    // More writes while readers='l0' keep both layouts and reader answers identical.
    exec(&pool, CHURN[2]).await;
    both_after_rollback(&pool, "writes-after-rollback").await;
    set_readers(&pool, "l3").await;
}
