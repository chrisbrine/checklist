//! Release-attributed bounded observation windows and counter-reset detection.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuildIdentity {
    pub(crate) service_version: String,
    pub(crate) build_commit: String,
    pub(crate) executable_sha256: Option<String>,
    pub(crate) process_started_at: Option<String>,
    pub(crate) build_profile: &'static str,
    pub(crate) transfer_edge_sha256: Option<String>,
    pub(crate) postgres_version: String,
    pub(crate) latest_migration: String,
}

impl BuildIdentity {
    pub(crate) fn current(
        postgres_version: String,
        latest_migration: String,
        executable_sha256: Option<String>,
        process_started_at: Option<String>,
    ) -> Self {
        let commit = option_env!("CHECKLIST_BUILD_COMMIT")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("development")
            .to_owned();
        let edge = option_env!("CHECKLIST_TRANSFER_EDGE_SHA256")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        Self {
            service_version: env!("CARGO_PKG_VERSION").to_owned(),
            build_commit: commit,
            executable_sha256,
            process_started_at,
            build_profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            transfer_edge_sha256: edge,
            postgres_version,
            latest_migration,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "service_version": self.service_version,
            "build_commit": self.build_commit,
            "executable_sha256": self.executable_sha256,
            "process_started_at": self.process_started_at,
            "build_profile": self.build_profile,
            "transfer_edge_sha256": self.transfer_edge_sha256,
            "postgres_version": self.postgres_version,
            "latest_migration": self.latest_migration,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResetBoundaries {
    pub(crate) db_stats_reset: Option<String>,
    pub(crate) pg_stat_statements_reset: Option<String>,
    pub(crate) pg_stat_statements_dealloc: Option<u64>,
    pub(crate) deploy_started_at: Option<String>,
}

impl ResetBoundaries {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "db_stats_reset": self.db_stats_reset,
            "pg_stat_statements_reset": self.pg_stat_statements_reset,
            "pg_stat_statements_dealloc": self.pg_stat_statements_dealloc,
            "deploy_started_at": self.deploy_started_at,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DbCounters {
    pub(crate) xact_commit: u64,
    pub(crate) xact_rollback: u64,
    pub(crate) blks_read: u64,
    pub(crate) blks_hit: u64,
    pub(crate) tup_returned: u64,
    pub(crate) tup_fetched: u64,
    pub(crate) tup_inserted: u64,
    pub(crate) tup_updated: u64,
    pub(crate) tup_deleted: u64,
    pub(crate) temp_files: u64,
    pub(crate) temp_bytes: u64,
    pub(crate) deadlocks: u64,
    pub(crate) conflicts: u64,
}

impl DbCounters {
    pub(crate) fn buffer_reads(&self) -> u64 {
        self.blks_read + self.blks_hit
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatementCounter {
    pub(crate) queryid: i64,
    pub(crate) calls: u64,
    pub(crate) rows: u64,
    pub(crate) shared_blks_hit: u64,
    pub(crate) shared_blks_read: u64,
    pub(crate) temp_blks_written: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ObservationSnapshot {
    pub(crate) observed_at_utc: String,
    pub(crate) build: BuildIdentity,
    pub(crate) resets: ResetBoundaries,
    pub(crate) db: DbCounters,
    pub(crate) statements: Option<Vec<StatementCounter>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttributionStatus {
    Attributed,
    Invalidated(&'static str),
}

impl AttributionStatus {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Attributed => "attributed",
            Self::Invalidated(reason) => reason,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowAttribution {
    pub(crate) status: AttributionStatus,
    pub(crate) started_at_utc: String,
    pub(crate) ended_at_utc: String,
    pub(crate) start_resets: ResetBoundaries,
    pub(crate) end_resets: ResetBoundaries,
    pub(crate) db_delta: Option<DbCounters>,
    pub(crate) active_statements: Vec<StatementCounter>,
}

pub(crate) fn attribute_window(
    start: &ObservationSnapshot,
    end: &ObservationSnapshot,
) -> WindowAttribution {
    let invalid = |reason: &'static str| WindowAttribution {
        status: AttributionStatus::Invalidated(reason),
        started_at_utc: start.observed_at_utc.clone(),
        ended_at_utc: end.observed_at_utc.clone(),
        start_resets: start.resets.clone(),
        end_resets: end.resets.clone(),
        db_delta: None,
        active_statements: Vec::new(),
    };
    if start.build != end.build {
        return invalid("release_boundary_crossed");
    }
    if window_predates_process_start(start, end) {
        return invalid("window_predates_process_start");
    }
    if resets_changed(&start.resets, &end.resets) {
        return invalid("counter_reset_detected");
    }
    let Some(db_delta) = subtract_db(&start.db, &end.db) else {
        return invalid("counter_regression_detected");
    };
    let active_statements = match (&start.statements, &end.statements) {
        (Some(before), Some(after)) => match subtract_statements(before, after) {
            Some(active) => active,
            None => return invalid("statement_counter_reset_detected"),
        },
        _ => Vec::new(),
    };
    WindowAttribution {
        status: AttributionStatus::Attributed,
        started_at_utc: start.observed_at_utc.clone(),
        ended_at_utc: end.observed_at_utc.clone(),
        start_resets: start.resets.clone(),
        end_resets: end.resets.clone(),
        db_delta: Some(db_delta),
        active_statements,
    }
}

fn window_predates_process_start(start: &ObservationSnapshot, end: &ObservationSnapshot) -> bool {
    let Ok(window_start) = OffsetDateTime::parse(&start.observed_at_utc, &Rfc3339) else {
        return false;
    };
    let boundaries = [
        start.build.process_started_at.as_deref(),
        end.build.process_started_at.as_deref(),
        start.resets.deploy_started_at.as_deref(),
        end.resets.deploy_started_at.as_deref(),
    ];
    boundaries
        .into_iter()
        .flatten()
        .filter_map(|raw| OffsetDateTime::parse(raw, &Rfc3339).ok())
        .any(|boundary| boundary > window_start)
}

fn resets_changed(before: &ResetBoundaries, after: &ResetBoundaries) -> bool {
    before.db_stats_reset != after.db_stats_reset
        || before.pg_stat_statements_reset != after.pg_stat_statements_reset
        || before.pg_stat_statements_dealloc != after.pg_stat_statements_dealloc
        || before.deploy_started_at != after.deploy_started_at
}

fn subtract_db(before: &DbCounters, after: &DbCounters) -> Option<DbCounters> {
    let vals = [
        (after.xact_commit, before.xact_commit),
        (after.xact_rollback, before.xact_rollback),
        (after.blks_read, before.blks_read),
        (after.blks_hit, before.blks_hit),
        (after.tup_returned, before.tup_returned),
        (after.tup_fetched, before.tup_fetched),
        (after.tup_inserted, before.tup_inserted),
        (after.tup_updated, before.tup_updated),
        (after.tup_deleted, before.tup_deleted),
        (after.temp_files, before.temp_files),
        (after.temp_bytes, before.temp_bytes),
        (after.deadlocks, before.deadlocks),
        (after.conflicts, before.conflicts),
    ];
    let mut diffs = [0_u64; 13];
    for (slot, (a, b)) in diffs.iter_mut().zip(vals) {
        *slot = a.checked_sub(b)?;
    }
    Some(DbCounters {
        xact_commit: diffs[0],
        xact_rollback: diffs[1],
        blks_read: diffs[2],
        blks_hit: diffs[3],
        tup_returned: diffs[4],
        tup_fetched: diffs[5],
        tup_inserted: diffs[6],
        tup_updated: diffs[7],
        tup_deleted: diffs[8],
        temp_files: diffs[9],
        temp_bytes: diffs[10],
        deadlocks: diffs[11],
        conflicts: diffs[12],
    })
}

fn subtract_statements(
    before: &[StatementCounter],
    after: &[StatementCounter],
) -> Option<Vec<StatementCounter>> {
    let prior: BTreeMap<i64, &StatementCounter> = before.iter().map(|s| (s.queryid, s)).collect();
    let mut active = Vec::new();
    for cur in after {
        let delta = match prior.get(&cur.queryid) {
            Some(prev) => StatementCounter {
                queryid: cur.queryid,
                calls: cur.calls.checked_sub(prev.calls)?,
                rows: cur.rows.checked_sub(prev.rows)?,
                shared_blks_hit: cur.shared_blks_hit.checked_sub(prev.shared_blks_hit)?,
                shared_blks_read: cur.shared_blks_read.checked_sub(prev.shared_blks_read)?,
                temp_blks_written: cur.temp_blks_written.checked_sub(prev.temp_blks_written)?,
            },
            None => cur.clone(),
        };
        if delta.calls > 0 {
            active.push(delta);
        }
    }
    Some(active)
}

pub(crate) fn utc_now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("format UTC RFC3339 timestamp")
}
