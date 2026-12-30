//! Durable incomplete-backup previews admit only the private worker's exact identities.
pub(crate) use checklist_difftest_support::identity as identity_fixture;

use checklist_domain::identity::Digest;
use checklist_store_backup_records::{self as backup_records, Selection};
use identity_fixture::Fixture;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn incomplete_retirement_admits_only_the_exact_managed_manifest() {
    let fixture = Fixture::new().await;
    let canonical = Uuid::new_v4().to_string();
    let historical = Uuid::new_v4().to_string();
    let mismatch = Uuid::new_v4().to_string();
    let protected = Uuid::new_v4().to_string();
    let cases = [
        (canonical.as_str(), canonical.as_str(), "backup", None),
        (
            historical.as_str(),
            historical.as_str(),
            "backup_manifest",
            None,
        ),
        (mismatch.as_str(), canonical.as_str(), "backup", None),
        ("legacy-untracked", "legacy-untracked", "backup", None),
        (
            protected.as_str(),
            protected.as_str(),
            "backup",
            Some("historical"),
        ),
    ];
    for (identity, locator, kind, protection) in cases {
        seed(&fixture.pool, identity, locator, kind, protection).await;
    }
    let mut tx = fixture.pool.begin().await.unwrap();
    let preview = backup_records::prune_preview(&mut tx, Selection::IncompleteOnly)
        .await
        .unwrap();
    assert_eq!(preview["prune_count"], 2);
    assert!(preserved(&preview, &mismatch, "exact_locator_unavailable"));
    assert!(preserved(
        &preview,
        "legacy-untracked",
        "exact_locator_unavailable"
    ));
    assert!(preserved(&preview, &protected, "protected_upgrade"));
    let staged = backup_records::admit_prune(&mut tx, Selection::IncompleteOnly, digest(&preview))
        .await
        .unwrap();
    let mut expected = [canonical, historical];
    expected.sort();
    let mut staged: Vec<_> = staged.into_iter().map(|row| row.backup_id).collect();
    staged.sort();
    assert_eq!(staged, expected);
    tx.commit().await.unwrap();
    let retired: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.backup_generations WHERE state='retiring' ORDER BY id COLLATE \"C\"",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(retired, expected);
}

#[checklist_test_pg::pg_test]
async fn incomplete_retirement_requires_review_after_protection_changes() {
    let fixture = Fixture::new().await;
    let id = Uuid::new_v4().to_string();
    seed(&fixture.pool, &id, &id, "backup", None).await;
    let preview = {
        let mut tx = fixture.pool.begin().await.unwrap();
        let preview = backup_records::prune_preview(&mut tx, Selection::IncompleteOnly)
            .await
            .unwrap();
        assert_eq!(preview["prune_count"], 1);
        tx.commit().await.unwrap();
        preview
    };
    sqlx::query("UPDATE checklist.backup_generations SET upgrade_protection='prepared',revision=2 WHERE id=$1")
        .bind(&id).execute(&fixture.pool).await.unwrap();
    let mut tx = fixture.pool.begin().await.unwrap();
    let result =
        backup_records::admit_prune(&mut tx, Selection::IncompleteOnly, digest(&preview)).await;
    assert_eq!(result.err().unwrap().code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    tx.rollback().await.unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
            .bind(id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(state, "incomplete");
}

fn digest(preview: &Value) -> Digest {
    serde_json::from_value(preview["preview_sha256"].clone()).unwrap()
}

fn preserved(preview: &Value, id: &str, reason: &str) -> bool {
    preview["snapshots"].as_array().unwrap().iter().any(|row| {
        row["backup_id"] == id
            && row["prune"] == false
            && row["keep_reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == reason)
    })
}

async fn seed(
    pool: &PgPool,
    generation: &str,
    locator: &str,
    kind: &str,
    protection: Option<&str>,
) {
    let object = Uuid::new_v4();
    let key = format!("system/backups/{locator}/manifest/{object}");
    let digest = Digest::hash(key.as_bytes());
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,
         bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,1,1,'checklist-recovery','operator_recovery',
          $3,'Fixture manifest',64,$4,'available',now(),now())",
    )
    .bind(object)
    .bind(kind)
    .bind(key)
    .bind(digest.as_bytes())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations
         (id,revision,state,created_at,manifest_object,manifest_sha256,upgrade_protection)
         VALUES($1,1,'incomplete',clock_timestamp(),$2,$3,$4)",
    )
    .bind(generation)
    .bind(object)
    .bind(digest.as_bytes())
    .bind(protection)
    .execute(pool)
    .await
    .unwrap();
}
