//! Async persistence tests for `Catalogs` and `DeclaredCatalogs` (CL-1009).

use checklist_cli_container_relay::{CatalogMode, Catalogs, DeclaredCatalogs, channel_key};
use checklist_client::commands::mcp::listing::DeclaredSnapshot;
use serde_json::json;
#[cfg(unix)]
use std::{
    fs::Permissions,
    os::unix::fs::{MetadataExt, PermissionsExt},
};
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};
use uuid::Uuid;

fn scratch_root(tag: &str) -> (PathBuf, u32) {
    let path = std::env::temp_dir().join(format!("cl1009-{tag}-{}", Uuid::new_v4()));
    #[cfg(unix)]
    {
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        let uid = fs::metadata(&path).unwrap().uid();
        (path, uid)
    }
    #[cfg(windows)]
    {
        checklist_client::transport::win32::dacl::create_private_dir(&path).unwrap();
        (path, 0)
    }
}

#[tokio::test]
async fn remember_async_persists_catalog_off_lock_and_survives_reopen() {
    let (root, uid) = scratch_root("catalog");
    let catalogs = Catalogs::open(&root, uid);
    let tools = vec![json!({"name": "task_get", "annotations": {"readOnlyHint": true}})];
    let saved = catalogs
        .remember_async("/workspaces/project", tools.clone(), CatalogMode::Full)
        .await;
    assert_eq!(*saved, tools);
    assert_eq!(
        *Catalogs::open(&root, uid).get("/workspaces/project"),
        tools
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn remember_background_and_remove_async_persist_cleanly() {
    let (root, uid) = scratch_root("declared");
    let catalogs = DeclaredCatalogs::open(&root, uid);
    let key = channel_key("async-ch", (1, 1), (2, 2));
    let snapshot = DeclaredSnapshot {
        channel: Some(BTreeMap::from([("task_get".to_owned(), 4)])),
        conversations: BTreeMap::new(),
    };
    catalogs.remember_background(&key, snapshot.clone());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while DeclaredCatalogs::open(&root, uid).get(&key) != snapshot {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    catalogs.remove_async(&key).await;
    assert_eq!(
        DeclaredCatalogs::open(&root, uid).get(&key),
        DeclaredSnapshot::default()
    );
    let _ = fs::remove_dir_all(&root);
}
