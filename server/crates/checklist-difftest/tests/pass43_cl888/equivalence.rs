use super::equivalence_seed::seed_all_21_reference_kinds;
use super::fixture::{
    AGED_HOURS, CommandSeed, init_purge_fixture, insert_command, seed_sweep_at_project,
    seed_ticket_at, wait_for_lock_query,
};
use super::identity_fixture::PROJECT;
use super::oracle::{RefKind, evaluate_oracle, observe_footprint};
use serde_json::json;

pub(crate) async fn multi_ticket_sweep_matches_oracle_and_negative_checks() {
    let f = init_purge_fixture().await;
    let seeded = seed_all_21_reference_kinds(&f.pool).await;
    seed_sweep_at_project(&f.pool, PROJECT).await;

    // Evaluate exact pre-sweep single-statement oracle BEFORE mutating DB.
    let expected = evaluate_oracle(&f.pool, &seeded.tickets, &seeded.snap_ids, None).await;
    let mut omitted_footprints = Vec::with_capacity(RefKind::ALL.len());
    for kind in RefKind::ALL {
        let mutated = evaluate_oracle(&f.pool, &seeded.tickets, &seeded.snap_ids, Some(kind)).await;
        omitted_footprints.push((kind, mutated));
    }

    // Run production multi-ticket sweep (all 4 tickets fit in 1 turn of 4!).
    f.store.retention_scan_turn().await.unwrap();

    let actual = observe_footprint(&f.pool, &seeded).await;

    // 1. 100% set equality against the exact single-statement reference oracle!
    assert_eq!(actual, expected, "production sweep diverged from oracle");

    // 2. Negative check: omitting ANY single reference kind out of all 21 fails equivalence!
    for (kind, mutated) in omitted_footprints {
        assert_ne!(
            mutated, actual,
            "negative check failed: omitting {kind:?} still matched production footprint!"
        );
    }

    // 3. RefKind::LateConcurrentWrite proof behind store_removal_fence FOR UPDATE!
    verify_late_concurrent_write_caught_under_fence().await;
}

async fn verify_late_concurrent_write_caught_under_fence() {
    let f = init_purge_fixture().await;
    seed_ticket_at(&f.pool, PROJECT, "t-late", "CL-8889", "st-done", AGED_HOURS).await;
    seed_sweep_at_project(&f.pool, PROJECT).await;

    let mut fence = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *fence)
        .await
        .unwrap();

    let race = async {
        wait_for_lock_query(&f.pool, "%store_removal_fence%FOR UPDATE%").await;
        insert_command(
            &f.pool,
            CommandSeed {
                id: "cmd-late-race",
                project: Some(PROJECT),
                method: "task_get",
                receipt_kind: "command",
                state: "succeeded",
                result: Some(json!({"task_id": "t-late"})),
                payload: None,
                protected: false,
                digest: "d-late",
            },
        )
        .await;
        fence.commit().await.unwrap();
    };
    let (turn, ()) = tokio::join!(f.store.retention_scan_turn(), race);
    turn.unwrap();

    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.commands WHERE command_id='cmd-late-race'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        state, "expired",
        "late command written between shared prescan and fence must expire"
    );
}
