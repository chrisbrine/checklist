use super::*;
use checklist_store_core::migrate;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn missing_inventory_seeks_global_catalog_receipts(pool: PgPool) {
    migrate(&pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("catalogs.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let mut seek = Seek {
        source: SOURCES.len(),
        ..Seek::default()
    };
    assert!(matches!(
        read(&mut db, "synthetic", false, false, seek.clone()).await,
        Err(Error::Rule("CURSOR_RESET"))
    ));
    let page = candidates(&mut db, "synthetic", &seek, 48).await.unwrap();
    assert_eq!(page.len(), 48);
    let settled = page[0].requirement.as_ref().unwrap();
    assert_eq!(settled["record_id"], "backup-historical-catalog:00-settled");
    assert_eq!(settled["relative_path"], "objects/backup-catalogs/settled");
    assert_eq!(settled["settled_loss"]["last_known_size"], 1);
    assert!(
        settled["catalog_key"]
            .as_str()
            .unwrap()
            .starts_with("system/imports/")
    );
    let malformed = page[1].requirement.as_ref().unwrap();
    assert_eq!(
        malformed["record_id"],
        "backup-historical-catalog:01-malformed"
    );
    assert!(malformed["catalog_key"].is_null());
    seek.id = page.last().unwrap().id.clone();
    let tail = candidates(&mut db, "synthetic", &seek, 48).await.unwrap();
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0].id, "backup-historical-catalog:48");
    assert_eq!(tail[2].id, "backup-historical-catalog:50");
    assert!(read(&mut db, "synthetic", false, true, seek).await.is_ok());
}
