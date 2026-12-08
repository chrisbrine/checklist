use super::{Catalogs, FILE};
use serde_json::json;
use std::{
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};
use uuid::Uuid;

const WORKSPACE: &str = "/workspaces/project";

/// An owned scratch state directory, removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-catalog-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_enrollment_catalog_is_listed_again_after_a_host_restart() {
    let dir = Dir::new();
    let first = Catalogs::open(&dir.0);
    assert!(first.get(WORKSPACE).is_empty());
    let schemas = [json!({"name":"ticket_get"}), json!({"name":"ticket_list"})];
    first.remember(WORKSPACE, &schemas);
    assert_eq!(first.get(WORKSPACE), schemas);
    assert!(first.get("/workspaces/other").is_empty());
    let metadata = fs::metadata(dir.0.join(FILE)).unwrap();
    assert_eq!(metadata.mode() & 0o7777, 0o600);
    let restarted = Catalogs::open(&dir.0);
    assert_eq!(restarted.get(WORKSPACE), schemas);
    restarted.remember(WORKSPACE, &schemas[..1]);
    assert_eq!(Catalogs::open(&dir.0).get(WORKSPACE), schemas[..1]);
}

#[test]
fn a_catalog_file_that_is_not_private_or_not_json_is_ignored() {
    let dir = Dir::new();
    let path = dir.0.join(FILE);
    fs::write(
        &path,
        serde_json::to_vec(&json!({WORKSPACE:[{"name":"x"}]})).unwrap(),
    )
    .unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    assert!(Catalogs::open(&dir.0).get(WORKSPACE).is_empty());
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(Catalogs::open(&dir.0).get(WORKSPACE), [json!({"name":"x"})]);
    fs::write(&path, b"not json").unwrap();
    let catalogs = Catalogs::open(&dir.0);
    assert!(catalogs.get(WORKSPACE).is_empty());
    catalogs.remember(WORKSPACE, &[json!({"name":"y"})]);
    assert_eq!(Catalogs::open(&dir.0).get(WORKSPACE), [json!({"name":"y"})]);
}
