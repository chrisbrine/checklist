//! Offline unit tests for memory separation, release/reset attribution, budgets, and sanitizer.

use super::budget_table::{MEASURED_BASELINES, WORKFLOW_BUDGETS};
use super::budgets::{verify_bounded_labels, verify_report_sanitized};
use super::fixture::{CANARY_RAW_ARG, CANARY_TICKET_BODY};
use super::memory::{
    MemorySeparation, cgroup_v2_dir, parse_cgroup_memory_stat, parse_cgroup_v2_relpath,
    parse_proc_status,
};
use super::window::{
    AttributionStatus, BuildIdentity, DbCounters, ObservationSnapshot, ResetBoundaries,
    StatementCounter, attribute_window,
};
use crate::COUNTING_ALLOCATOR;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn memory_separation_parsers_handle_container_host_and_unavailable() {
    let _guard = crate::lock_suite();
    let status = "VmHWM:\t   32000 kB\nVmRSS:\t   24000 kB\nRssAnon:\t   16000 kB\nRssFile:\t    8000 kB\nRssShmem:\t       0 kB\n";
    let smaps = "Pss:                20000 kB\nPss_Anon:           16000 kB\nPss_File:            4000 kB\nPrivate_Dirty:      15500 kB\n";
    let rss = parse_proc_status(status, Some(smaps));
    assert_eq!(rss.rss_bytes, Some(24_000 * 1024));
    assert_eq!(rss.peak_rss_bytes, Some(32_000 * 1024));
    assert_eq!(rss.pss_bytes, Some(20_000 * 1024));
    assert!(rss.unavailable_reason.is_none());

    let missing_rss = parse_proc_status("Name:\tworker\n", None);
    assert_eq!(
        missing_rss.unavailable_reason,
        Some("proc_status_missing_rss")
    );

    assert_eq!(parse_cgroup_v2_relpath("0::/\n"), Some("/"));
    let (root_dir, root_scope) = cgroup_v2_dir("/");
    assert_eq!(
        (root_dir, root_scope),
        (PathBuf::from("/sys/fs/cgroup"), "container_root")
    );
    let leaf_rel =
        parse_cgroup_v2_relpath("0::/user.slice/user-1002.slice/session-1.scope\n").unwrap();
    let (leaf_dir, leaf_scope) = cgroup_v2_dir(leaf_rel);
    assert_eq!(leaf_scope, "cgroup_v2_leaf");
    assert!(leaf_dir.ends_with("session-1.scope"));

    let stat = "anon 1048576\nfile 4194304\nactive_file 1048576\ninactive_file 3145728\nfile_mapped 524288\nfile_dirty 4096\nslab 262144\nkernel 524288\n";
    let cache =
        parse_cgroup_memory_stat("container_root", stat, Some("6291456\n"), Some("8388608\n"))
            .expect("parse memory.stat");
    assert_eq!(cache.file_bytes, 4_194_304);
    assert_eq!(cache.anon_bytes, Some(1_048_576));
    assert_eq!(cache.current_bytes, Some(6_291_456));

    let live = MemorySeparation::capture(&COUNTING_ALLOCATOR);
    assert!(live.allocator_usage.process_peak_allocated_bytes > 0);
}

fn make_dec18_snapshot(
    at: &str,
    build: BuildIdentity,
    resets: ResetBoundaries,
    blks_hit: u64,
    statements: Vec<StatementCounter>,
) -> ObservationSnapshot {
    ObservationSnapshot {
        observed_at_utc: at.into(),
        build,
        resets,
        db: DbCounters {
            blks_hit,
            temp_bytes: 500_000_000,
            ..DbCounters::default()
        },
        statements: Some(statements),
    }
}

fn dec18_builds_and_resets() -> (BuildIdentity, BuildIdentity, ResetBoundaries) {
    // Both builds report build_commit="development" (no --build-arg in deploy runner);
    // self-determined executable_sha256 + process_started_at distinguish the release.
    let base_build = BuildIdentity {
        service_version: "0.1.0".into(),
        build_commit: "development".into(),
        executable_sha256: Some("aa".repeat(32)),
        process_started_at: Some("2026-12-17T04:00:00Z".into()),
        build_profile: "release",
        transfer_edge_sha256: None,
        postgres_version: "19.0".into(),
        latest_migration: "070233".into(),
    };
    let new_build = BuildIdentity {
        executable_sha256: Some("bb".repeat(32)),
        process_started_at: Some("2026-12-17T19:00:00Z".into()),
        ..base_build.clone()
    };
    let resets = ResetBoundaries {
        db_stats_reset: None,
        pg_stat_statements_reset: Some("2026-12-17T04:48:24.109809Z".into()),
        pg_stat_statements_dealloc: Some(0),
        deploy_started_at: None,
    };
    (base_build, new_build, resets)
}

fn dec18_fixture_snapshots() -> (
    ObservationSnapshot,
    ObservationSnapshot,
    ObservationSnapshot,
) {
    let (base_build, new_build, resets) = dec18_builds_and_resets();
    // Mirrors production queryid 7421542751093763443 frozen at 9,138 calls & 76.6M temp blocks.
    let legacy = StatementCounter {
        queryid: 7_421_542_751_093_763_443,
        calls: 9_138,
        rows: 83_488,
        shared_blks_hit: 291_081_538,
        shared_blks_read: 134_382_349,
        temp_blks_written: 76_645_572,
    };
    let preseal_before = StatementCounter {
        queryid: 1_905_715_019_008_819_700,
        calls: 10,
        rows: 10,
        shared_blks_hit: 100_000,
        shared_blks_read: 50,
        temp_blks_written: 0,
    };
    let preseal_after = StatementCounter {
        calls: 25,
        rows: 25,
        shared_blks_hit: 250_000,
        shared_blks_read: 80,
        ..preseal_before
    };
    let s1 = make_dec18_snapshot(
        "2026-12-17T18:59:00Z",
        base_build,
        resets.clone(),
        100,
        vec![legacy.clone()],
    );
    let s2 = make_dec18_snapshot(
        "2026-12-18T10:00:00Z",
        new_build.clone(),
        resets.clone(),
        200,
        vec![legacy.clone(), preseal_before],
    );
    let s3 = make_dec18_snapshot(
        "2026-12-18T11:00:00Z",
        new_build,
        resets,
        350,
        vec![legacy, preseal_after],
    );
    (s1, s2, s3)
}

#[test]
fn release_boundary_and_counter_reset_refuse_historical_misattribution() {
    let _guard = crate::lock_suite();
    let (snap_old, snap_new_start, snap_new_end) = dec18_fixture_snapshots();
    assert_eq!(
        attribute_window(&snap_old, &snap_new_start).status,
        AttributionStatus::Invalidated("release_boundary_crossed")
    );

    let bounded = attribute_window(&snap_new_start, &snap_new_end);
    assert_eq!(bounded.status, AttributionStatus::Attributed);
    assert_eq!(bounded.db_delta.as_ref().unwrap().temp_bytes, 0);
    assert_eq!(bounded.active_statements.len(), 1);
    assert_eq!(
        bounded.active_statements[0].queryid,
        1_905_715_019_008_819_700
    );
    assert_eq!(bounded.active_statements[0].calls, 15);
    assert_eq!(bounded.active_statements[0].temp_blks_written, 0);

    // Same build_commit="development" and same executable_sha256, but window predates server start.
    let mut pre_restart_start = snap_new_start.clone();
    pre_restart_start.observed_at_utc = "2026-12-17T18:59:59Z".into();
    assert_eq!(
        attribute_window(&pre_restart_start, &snap_new_end).status,
        AttributionStatus::Invalidated("window_predates_process_start")
    );

    let mut snap_after_reset = snap_new_end;
    snap_after_reset.resets.pg_stat_statements_reset = Some("2026-12-18T11:30:00Z".into());
    assert_eq!(
        attribute_window(&snap_new_start, &snap_after_reset).status,
        AttributionStatus::Invalidated("counter_reset_detected")
    );
}

#[test]
fn shipped_budgets_catch_query_and_doubling_regressions() {
    let _guard = crate::lock_suite();
    assert_eq!(MEASURED_BASELINES.len(), WORKFLOW_BUDGETS.len());
    for (base, budget) in MEASURED_BASELINES.iter().zip(WORKFLOW_BUDGETS.iter()) {
        assert_eq!(base.id, budget.id);
        assert!(
            base.queries + 2 > budget.max_queries,
            "{}: +2 queries must fail shipped ceiling {}",
            base.id,
            budget.max_queries
        );
        assert!(
            base.pg_result_bytes * 2 > budget.max_pg_result_bytes,
            "{}: 2x PG bytes ({}) must fail shipped ceiling {}",
            base.id,
            base.pg_result_bytes * 2,
            budget.max_pg_result_bytes
        );
        assert!(
            base.buffer_reads * 2 > budget.max_buffer_reads,
            "{}: 2x buffer reads ({}) must fail shipped ceiling {}",
            base.id,
            base.buffer_reads * 2,
            budget.max_buffer_reads
        );
    }
}

#[test]
fn privacy_sanitizer_and_bounded_labels_reject_leaks() {
    let _guard = crate::lock_suite();
    assert!(verify_report_sanitized("{\"workflow\":\"read_task_context\"}").is_ok());
    assert!(verify_report_sanitized(CANARY_TICKET_BODY).is_err());
    assert!(verify_report_sanitized(CANARY_RAW_ARG).is_err());
    assert!(verify_report_sanitized("Bearer secret-token").is_err());
    assert!(verify_report_sanitized("claim_token=abc").is_err());
    assert!(verify_report_sanitized("/workspaces/checklist/secret").is_err());

    let ok = json!({"workflows": [{"workflow": "read_task_context", "category": "reads"}]});
    assert!(verify_bounded_labels(&ok).is_ok());
    let bad = json!({"workflows": [{"workflow": "ticket-uuid-1234", "category": "dynamic"}]});
    let errs = verify_bounded_labels(&bad).expect_err("unbounded labels must fail");
    assert_eq!(errs.len(), 2);
}
