//! PostgreSQL 19 proofs for importer `task.sql` normalization and migration `070242`
//! backfill idempotency (CL-773).

use super::{EPIC, TicketSeed, insert_ticket};
use crate::registry::tests::{Fixture, PROJECT};
use serde_json::{Value, json};

const IMPORTER_TASK_SQL: &str =
    include_str!("../../../../../checklist-store-records/src/importer/project/sql/task.sql");
const BACKFILL_SQL: &str = include_str!(
    "../../../../../checklist-store-core/migrations/070242_backfill_ticket_priority_and_kind.sql"
);

pub(super) async fn check_all(fixture: &Fixture) {
    check_importer_task_sql(fixture).await;
    check_backfill_migration_070242(fixture).await;
}

async fn check_importer_task_sql(fixture: &Fixture) {
    let cases = [
        (
            "imp-omitted",
            9_001_i64,
            json!({
                "key": "IMP-1", "epic_id": EPIC, "status_id": "queued",
                "title": "Omitted priority and kind", "brief": "Imported",
                "tag_ids": []
            }),
            (Some("work"), Some("normal"), Some("draft")),
        ),
        (
            "imp-null",
            9_002_i64,
            json!({
                "key": "IMP-2", "epic_id": EPIC, "status_id": "queued",
                "title": "Explicit null priority and kind", "brief": "Imported",
                "kind": null, "priority": null, "readiness": "ready", "tag_ids": []
            }),
            (Some("work"), Some("normal"), Some("ready")),
        ),
        (
            "imp-explicit",
            9_003_i64,
            json!({
                "key": "IMP-3", "epic_id": EPIC, "status_id": "queued",
                "title": "Explicit bug and high", "brief": "Imported",
                "kind": "bug", "priority": "high", "readiness": "ready", "tag_ids": []
            }),
            (Some("bug"), Some("high"), Some("ready")),
        ),
        (
            "imp-purged",
            9_004_i64,
            json!({
                "key": "IMP-4", "title": "Purged ticket", "purged": true,
                "kind": null, "priority": null, "tag_ids": []
            }),
            (None, None, None),
        ),
    ];
    for (id, ord, payload, expected) in cases {
        run_importer_task(fixture, id, ord, &payload).await;
        let stored = fetch_kind_priority_readiness(fixture, id).await;
        assert_eq!(
            (
                stored.0.as_deref(),
                stored.1.as_deref(),
                stored.2.as_deref()
            ),
            expected,
            "importer stored unexpected values for {id}"
        );
    }
}

async fn run_importer_task(fixture: &Fixture, id: &str, ord: i64, payload: &Value) {
    sqlx::query(IMPORTER_TASK_SQL)
        .bind(id)
        .bind(PROJECT)
        .bind(1_i64)
        .bind(ord)
        .bind(payload)
        .bind("task")
        .execute(&fixture.pool)
        .await
        .unwrap();
}

async fn check_backfill_migration_070242(fixture: &Fixture) {
    for (id, key, kind, priority) in [
        ("bf-both-null", "BF-1", None, None),
        ("bf-prio-null", "BF-2", Some("bug"), None),
        ("bf-kind-null", "BF-3", None, Some("low")),
    ] {
        insert_ticket(
            fixture,
            TicketSeed {
                id,
                key,
                epic: EPIC,
                status: "queued",
                kind,
                priority,
                sort_order: 1,
            },
        )
        .await;
    }
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,title,archived,trashed,purged)
         VALUES($1,'bf-purged','BF-4',1,'Purged ticket',true,true,true)",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();

    let first = sqlx::query(BACKFILL_SQL)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(
        first.rows_affected() >= 3,
        "expected at least 3 backfilled rows"
    );

    let second = sqlx::query(BACKFILL_SQL)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        second.rows_affected(),
        0,
        "migration 070242 must be idempotent"
    );

    for (id, expected) in [
        ("bf-both-null", (Some("work"), Some("normal"))),
        ("bf-prio-null", (Some("bug"), Some("normal"))),
        ("bf-kind-null", (Some("work"), Some("low"))),
        ("bf-purged", (None, None)),
    ] {
        let (kind, priority, _) = fetch_kind_priority_readiness(fixture, id).await;
        assert_eq!(
            (kind.as_deref(), priority.as_deref()),
            expected,
            "unexpected post-backfill columns for {id}"
        );
    }
}

async fn fetch_kind_priority_readiness(
    fixture: &Fixture,
    id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT kind, priority, readiness FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}
