//! PostgreSQL 19 proofs for migration `070242` backfill idempotency (CL-773).

use super::{EPIC, TicketSeed, insert_ticket};
use crate::registry::tests::{Fixture, PROJECT};

const BACKFILL_SQL: &str = include_str!(
    "../../../../../checklist-store-core/migrations/070242_backfill_ticket_priority_and_kind.sql"
);

pub(super) async fn check_all(fixture: &Fixture) {
    check_backfill_migration_070242(fixture).await;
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
