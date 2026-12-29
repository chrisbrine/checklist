//! CL-996 regressions: retirement pruning of `backup_capture_locators`,
//! bounded maintenance sweeping for already-retired backup generations,
//! bounded cleanup of expired `auth_tokens`, and index-backed query plans.

use super::*;
use crate::base::Lane;
use checklist_store_backup_records::{Retirement, finish_retirement};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

async fn seed_managed_object(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects
            (id,object_series_id,project_id,kind,revision,object_version,bucket,bucket_role,
             object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'attachment',1,1,'managed','managed',$3,'f',64,
                 decode(repeat('11',32),'hex'),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(format!("projects/{PROJECT}/attachments/{id}/v1"))
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn seed_generation_with_locators(
    pool: &PgPool,
    backup_id: &str,
    state: &str,
    retirement: Option<&Value>,
    count: usize,
) -> Vec<Uuid> {
    sqlx::query(
        "INSERT INTO checklist.backup_generations
            (id,revision,state,created_at,retirement)
         VALUES ($1,1,$2,clock_timestamp(),$3)",
    )
    .bind(backup_id)
    .bind(state)
    .bind(retirement)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_capture_barriers(backup_id,state)
         VALUES ($1,'aborted')",
    )
    .bind(backup_id)
    .execute(pool)
    .await
    .unwrap();
    let mut object_ids = Vec::with_capacity(count);
    for idx in 0..count {
        let object_id = seed_managed_object(pool).await;
        sqlx::query(
            "INSERT INTO checklist.backup_capture_locators
                (backup_id,object_id,size,sha256,locator,released_at)
             VALUES ($1,$2,64,decode(repeat('11',32),'hex'),'{}'::jsonb,
                     CASE WHEN $3 THEN clock_timestamp() ELSE NULL END)",
        )
        .bind(backup_id)
        .bind(object_id)
        .bind(idx % 2 == 0)
        .execute(pool)
        .await
        .unwrap();
        object_ids.push(object_id);
    }
    object_ids
}

async fn locator_count(pool: &PgPool, backup_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.backup_capture_locators WHERE backup_id=$1",
    )
    .bind(backup_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn seed_auth_token(pool: &PgPool, expires_offset: &str, absolute_offset: &str) -> Uuid {
    let id = Uuid::new_v4();
    let family = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.auth_tokens
            (id,family_id,issuer_id,issuer_generation,audience,kind,verifier,verifier_version,
             expires_at,absolute_expires_at)
         VALUES ($1,$2,$3,1,'agent','access',decode(repeat('22',32),'hex'),1,
                 clock_timestamp() + $4::interval,
                 clock_timestamp() + $5::interval)",
    )
    .bind(id)
    .bind(family)
    .bind(ISSUER)
    .bind(expires_offset)
    .bind(absolute_offset)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn remaining_tokens(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM checklist.auth_tokens ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn finish_retirement_deletes_retired_backup_capture_locators_only() {
    let fixture = Fixture::ordinary().await;
    let retiring_id = Uuid::new_v4().to_string();
    let active_id = Uuid::new_v4().to_string();
    let intent = json!({"intent_id": Uuid::new_v4(), "manifest": {"object_id": Uuid::new_v4()}});
    seed_generation_with_locators(&fixture.pool, &retiring_id, "retiring", Some(&intent), 3).await;
    seed_generation_with_locators(&fixture.pool, &active_id, "complete", None, 2).await;

    let proof = Retirement {
        backup_id: retiring_id.clone(),
        intent,
    };
    let (mut tx, _) = fixture.store.begin(Lane::Write).await.unwrap();
    finish_retirement(&mut tx, &proof).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(locator_count(&fixture.pool, &retiring_id).await, 0);
    assert_eq!(locator_count(&fixture.pool, &active_id).await, 2);

    // Repeating finish_retirement with the same proof stays idempotent.
    let (mut retry_tx, _) = fixture.store.begin(Lane::Write).await.unwrap();
    finish_retirement(&mut retry_tx, &proof).await.unwrap();
    retry_tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn prune_retired_capture_locators_drains_bounded_batches_and_skips_locked() {
    let fixture = Fixture::ordinary().await;
    let retired_a = Uuid::new_v4().to_string();
    let retired_b = Uuid::new_v4().to_string();
    let complete_id = Uuid::new_v4().to_string();
    let retiring_id = Uuid::new_v4().to_string();
    let tombstone = json!({"intent_sha256": "a".repeat(64)});
    let objs_a =
        seed_generation_with_locators(&fixture.pool, &retired_a, "retired", Some(&tombstone), 3)
            .await;
    seed_generation_with_locators(&fixture.pool, &retired_b, "retired", Some(&tombstone), 2).await;
    seed_generation_with_locators(&fixture.pool, &complete_id, "complete", None, 2).await;
    seed_generation_with_locators(&fixture.pool, &retiring_id, "retiring", Some(&tombstone), 2)
        .await;

    error(
        fixture.store.prune_retired_capture_locators(0).await,
        "INVALID_INPUT",
    );
    error(
        fixture.store.prune_retired_capture_locators(1001).await,
        "INVALID_INPUT",
    );

    // Lock one orphaned row concurrently; SKIP LOCKED must still prune unlocked rows.
    let mut locker = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM checklist.backup_capture_locators WHERE backup_id=$1 AND object_id=$2 FOR UPDATE",
    )
    .bind(&retired_a)
    .bind(objs_a[0])
    .fetch_one(&mut *locker)
    .await
    .unwrap();

    let first = fixture
        .store
        .prune_retired_capture_locators(2)
        .await
        .unwrap();
    assert_eq!(first, 2);
    assert_eq!(locator_count(&fixture.pool, &retired_a).await, 1);
    locker.rollback().await.unwrap();

    let second = fixture
        .store
        .prune_retired_capture_locators(2)
        .await
        .unwrap();
    let third = fixture
        .store
        .prune_retired_capture_locators(2)
        .await
        .unwrap();
    let fourth = fixture
        .store
        .prune_retired_capture_locators(2)
        .await
        .unwrap();
    assert_eq!((second, third, fourth), (2, 1, 0));
    assert_eq!(locator_count(&fixture.pool, &retired_a).await, 0);
    assert_eq!(locator_count(&fixture.pool, &retired_b).await, 0);
    assert_eq!(locator_count(&fixture.pool, &complete_id).await, 2);
    assert_eq!(locator_count(&fixture.pool, &retiring_id).await, 2);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn prune_expired_auth_tokens_protects_active_and_recent_tokens() {
    let fixture = Fixture::ordinary().await;
    let mut old_ids = Vec::new();
    for day in 8..13 {
        let offset = format!("-{day} days");
        old_ids.push(seed_auth_token(&fixture.pool, &offset, &offset).await);
    }
    let active = seed_auth_token(&fixture.pool, "10 minutes", "30 days").await;
    let recent_both = seed_auth_token(&fixture.pool, "-6 days", "-6 days").await;
    let recent_abs = seed_auth_token(&fixture.pool, "-10 days", "20 days").await;
    let recent_abs_past = seed_auth_token(&fixture.pool, "-10 days", "-3 days").await;
    let recent_exp = seed_auth_token(&fixture.pool, "-3 days", "-10 days").await;

    error(
        fixture.store.prune_expired_auth_tokens(0).await,
        "INVALID_INPUT",
    );
    error(
        fixture.store.prune_expired_auth_tokens(201).await,
        "INVALID_INPUT",
    );

    let mut locker = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.auth_tokens WHERE id=$1 FOR UPDATE")
        .bind(old_ids[0])
        .fetch_one(&mut *locker)
        .await
        .unwrap();
    assert_eq!(fixture.store.prune_expired_auth_tokens(2).await.unwrap(), 2);
    locker.rollback().await.unwrap();

    assert_eq!(fixture.store.prune_expired_auth_tokens(2).await.unwrap(), 2);
    assert_eq!(fixture.store.prune_expired_auth_tokens(2).await.unwrap(), 1);
    assert_eq!(fixture.store.prune_expired_auth_tokens(2).await.unwrap(), 0);

    let mut expected_kept = vec![active, recent_both, recent_abs, recent_abs_past, recent_exp];
    expected_kept.sort();
    assert_eq!(remaining_tokens(&fixture.pool).await, expected_kept);
}

async fn explain_plan_text(pool: &PgPool, sql: &str) -> String {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let row = sqlx::raw_sql(AssertSqlSafe(format!(
        "EXPLAIN (GENERIC_PLAN, FORMAT JSON) {sql}"
    )))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let plan: Value = sqlx::Row::get(&row, 0);
    tx.rollback().await.unwrap();
    plan.to_string()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn maintenance_pruning_queries_use_expected_indexes() {
    let fixture = Fixture::ordinary().await;
    let locator_plan = explain_plan_text(
        &fixture.pool,
        "WITH doomed AS (
             SELECT backup_id, object_id
             FROM checklist.backup_capture_locators
             WHERE backup_id = $1::checklist.entity_id
               AND object_id >= $2::uuid
               AND object_id <= $3::uuid
             ORDER BY object_id
             LIMIT $4::bigint
             FOR UPDATE SKIP LOCKED
         )
         DELETE FROM checklist.backup_capture_locators l
         USING doomed d
         WHERE l.backup_id = d.backup_id AND l.object_id = d.object_id",
    )
    .await;
    let token_select_plan = explain_plan_text(
        &fixture.pool,
        "SELECT id
         FROM checklist.auth_tokens
         WHERE expires_at < $1::timestamptz
           AND absolute_expires_at < $1::timestamptz
         ORDER BY expires_at
         LIMIT $2::bigint
         FOR UPDATE SKIP LOCKED",
    )
    .await;
    let token_delete_plan = explain_plan_text(
        &fixture.pool,
        "DELETE FROM checklist.auth_tokens WHERE id = ANY($1::uuid[])",
    )
    .await;
    assert!(
        locator_plan.contains("backup_capture_locators_pkey"),
        "expected backup_capture_locators_pkey in {locator_plan}"
    );
    assert!(
        token_select_plan.contains("auth_token_expiry_idx"),
        "expected auth_token_expiry_idx in {token_select_plan}"
    );
    assert!(
        token_delete_plan.contains("auth_tokens_pkey"),
        "expected auth_tokens_pkey in {token_delete_plan}"
    );
}
