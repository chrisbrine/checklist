//! CL-1005 Round 1 Rework: SQL 3VL regression proof for `deletion_files.sql` and
//! non-UUID `CASE` guard proof for `deletion_edges.sql`.
use crate::identity_fixture::{Fixture, PROJECT};
use sqlx::PgPool;
use uuid::Uuid;

const DELETION_FILES: &str =
    include_str!("../../../checklist-store-media-deletion/src/deletion_files.sql");
const DELETION_EDGES: &str =
    include_str!("../../../checklist-store-media-deletion/src/deletion_edges.sql");

#[derive(sqlx::FromRow)]
struct FileReasonRow {
    object_id: Uuid,
    reason: String,
}

async fn seed_media_object(pool: &PgPool, id: Uuid, series: Uuid, key: &str, ref_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
            bucket,bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$2,$3,'media',1,1,'fixture','managed',$4,$4,16,
            sha256(convert_to($4,'UTF8')),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(id)
    .bind(series)
    .bind(PROJECT)
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
         VALUES($1,'media_item_target','target-3vl','original',$2,true),
               ($1,'object_series',$3,'current',$2,true)",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(ref_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_deletion_files_reasons(pool: &PgPool, non_uuid: Uuid, upper: Uuid, canon: Uuid) {
    let targets = vec!["target-3vl".to_owned()];
    let empty: Vec<String> = Vec::new();
    let rows: Vec<FileReasonRow> = sqlx::query_as(DELETION_FILES)
        .bind(PROJECT)
        .bind(&targets)
        .bind(100_i64)
        .bind(&empty)
        .bind(&empty)
        .bind(&empty)
        .fetch_all(pool)
        .await
        .unwrap();
    let reason_of = |id: Uuid| -> &str {
        rows.iter()
            .find(|r| r.object_id == id)
            .unwrap_or_else(|| panic!("missing object {id} in deletion_files output"))
            .reason
            .as_str()
    };
    assert_eq!(reason_of(non_uuid), "shared_reference");
    assert_eq!(reason_of(upper), "shared_reference");
    assert_eq!(reason_of(canon), "backup_required");
}

async fn assert_deletion_edges_non_uuid_safe(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL plan_cache_mode = 'force_generic_plan'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let bad_att = vec!["not-a-uuid-attachment".to_owned()];
    let empty: Vec<String> = Vec::new();
    let blocked: Option<(String, String)> = sqlx::query_as(DELETION_EDGES)
        .bind(PROJECT)
        .bind(&bad_att)
        .bind(&bad_att)
        .bind(&empty)
        .bind(&empty)
        .bind(None::<Vec<String>>)
        .bind(None::<String>)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
    assert!(blocked.is_none());
    tx.rollback().await.unwrap();
}

pub(crate) async fn non_uuid_object_series_ref_blocks_deletion() {
    let fixture = Fixture::new().await;
    let (non_uuid_obj, non_uuid_series) = (Uuid::new_v4(), Uuid::new_v4());
    let (upper_obj, upper_series) = (Uuid::new_v4(), Uuid::new_v4());
    let (canon_obj, canon_series) = (Uuid::new_v4(), Uuid::new_v4());
    for (obj, ser, key, ref_id) in [
        (non_uuid_obj, non_uuid_series, "projects/fixture/3vl/non-uuid.bin", "legacy-non-uuid-series".to_owned()),
        (upper_obj, upper_series, "projects/fixture/3vl/upper-uuid.bin", upper_series.to_string().to_uppercase()),
        (canon_obj, canon_series, "projects/fixture/3vl/canonical.bin", canon_series.to_string()),
    ] {
        seed_media_object(&fixture.pool, obj, ser, key, &ref_id).await;
    }
    assert_deletion_files_reasons(&fixture.pool, non_uuid_obj, upper_obj, canon_obj).await;
    assert_deletion_edges_non_uuid_safe(&fixture.pool).await;
}
