use super::{Catalogs, DEEP_COMPARISONS, FILE, intern, read_private, write_private};
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs::Permissions;
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

const WORKSPACE: &str = "/workspaces/project";
pub(crate) struct Dir(pub(crate) PathBuf);
pub(crate) fn deep_comparisons() -> usize {
    DEEP_COMPARISONS.with(std::cell::Cell::get)
}
impl Dir {
    pub(crate) fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-catalog-{}", Uuid::new_v4()));
        #[cfg(unix)]
        { fs::create_dir(&dir).unwrap(); fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap(); }
        #[cfg(windows)]
        checklist_client::transport::win32::dacl::create_private_dir(&dir).unwrap();
        Self(dir)
    }
    pub(crate) fn uid(&self) -> u32 {
        #[cfg(unix)] { fs::metadata(&self.0).unwrap().uid() }
        #[cfg(windows)] { 0 }
    }
    pub(crate) fn write_non_private(&self, file: &str, bytes: &[u8]) {
        let path = self.0.join(file);
        #[cfg(unix)]
        { fs::write(&path, bytes).unwrap(); fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap(); }
        #[cfg(windows)]
        {
            write_private(&self.0, file, bytes).unwrap();
            assert!(std::process::Command::new("icacls").arg(&path).args(["/grant", "*S-1-5-32-545:(R)"]).status().unwrap().success());
        }
    }
    pub(crate) fn write_private_fixture(&self, file: &str, bytes: &[u8]) { write_private(&self.0, file, bytes).unwrap(); }
    pub(crate) fn assert_private(&self, file: &str) {
        let path = self.0.join(file);
        #[cfg(unix)] assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        #[cfg(windows)]
        {
            let f = checklist_client::transport::win32::fs::open_nofollow(&path, true).unwrap();
            checklist_client::transport::win32::dacl::verify_user_only_dacl(&f).unwrap();
        }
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
    let uid = dir.uid();
    let first = Catalogs::open(&dir.0, uid);
    assert!(first.get(WORKSPACE).is_empty());
    let schemas = [json!({"name":"ticket_get"}), json!({"name":"ticket_list"})];
    first.remember(WORKSPACE, schemas.to_vec());
    assert_eq!(*first.get(WORKSPACE), schemas);
    assert!(first.get("/workspaces/other").is_empty());
    dir.assert_private(FILE);
    let restarted = Catalogs::open(&dir.0, uid);
    assert_eq!(*restarted.get(WORKSPACE), schemas);
    restarted.remember(WORKSPACE, schemas[..1].to_vec());
    assert_eq!(*Catalogs::open(&dir.0, uid).get(WORKSPACE), schemas[..1]);
}
#[test]
fn a_catalog_file_that_is_not_private_or_not_json_is_ignored() {
    let dir = Dir::new();
    let uid = dir.uid();
    let raw = serde_json::to_vec(&json!({WORKSPACE:[{"name":"x"}]})).unwrap();
    dir.write_non_private(FILE, &raw);
    assert!(Catalogs::open(&dir.0, uid).get(WORKSPACE).is_empty());
    dir.write_private_fixture(FILE, &raw);
    assert_eq!(*Catalogs::open(&dir.0, uid).get(WORKSPACE), [json!({"name":"x"})]);
    dir.write_private_fixture(FILE, b"not json");
    let catalogs = Catalogs::open(&dir.0, uid);
    assert!(catalogs.get(WORKSPACE).is_empty());
    catalogs.remember(WORKSPACE, vec![json!({"name":"y"})]);
    assert_eq!(
        *Catalogs::open(&dir.0, uid).get(WORKSPACE),
        [json!({"name":"y"})]
    );
}
fn stored(catalogs: &Catalogs, ws: &str) -> Arc<[Value]> {
    Arc::clone(&catalogs.store.entries.lock().unwrap()[ws])
}
fn discovered(marker: &str) -> Vec<Value> {
    vec![
        json!({"name": "task_get", "description": marker, "annotations": {"readOnlyHint": true}}),
        json!({"name": "task_create", "annotations": {"readOnlyHint": false}}),
    ]
}
#[test]
fn enrollments_that_discover_an_unchanged_catalog_share_it_without_a_rewrite() {
    let dir = Dir::new();
    let catalogs = Catalogs::open(&dir.0, dir.uid());
    let marker = Uuid::new_v4().to_string();
    let first = catalogs.remember(WORKSPACE, discovered(&marker));
    assert!(Arc::ptr_eq(&stored(&catalogs, WORKSPACE), &first));
    let path = dir.0.join(FILE);
    fs::remove_file(&path).unwrap();
    for _ in 0..3 {
        assert!(Arc::ptr_eq(
            &catalogs.remember(WORKSPACE, discovered(&marker)),
            &first
        ));
    }
    assert!(!path.exists());
    let other = catalogs.remember("/workspaces/other", discovered(&marker));
    assert!(Arc::ptr_eq(&other, &first) && Arc::ptr_eq(&catalogs.get("/workspaces/other"), &first));
    let reopened = Catalogs::open(&dir.0, dir.uid());
    assert!(Arc::ptr_eq(&stored(&reopened, WORKSPACE), &first));
    fs::remove_file(&path).unwrap();
    catalogs.remember(WORKSPACE, discovered(&marker)[..1].to_vec());
    assert!(path.exists());
    assert_eq!(
        *Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE),
        discovered(&marker)[..1]
    );
    let released = Arc::downgrade(&first);
    drop((first, other, catalogs, reopened));
    assert!(released.upgrade().is_none());
}
#[test]
fn only_equal_catalogs_share_one_copy() {
    let cat = discovered(&Uuid::new_v4().to_string());
    let shared = intern(cat.clone());
    assert!(Arc::ptr_eq(&shared, &intern(cat.clone())));
    let mut changed = cat.clone();
    changed[1]["description"] = json!("changed");
    assert!(!Arc::ptr_eq(&shared, &intern(changed.clone())));
    assert!(!Arc::ptr_eq(
        &shared,
        &intern(vec![cat[1].clone(), cat[0].clone()])
    ));
    assert!(!Arc::ptr_eq(&shared, &intern(cat[..1].to_vec())));
    assert_eq!(*intern(changed.clone()), changed);
}
#[test]
fn preserve_capture_refreshes_definitions_while_keeping_capture_and_workspace_adapted_tools() {
    let dir = Dir::new();
    let catalogs = Catalogs::open(&dir.0, dir.uid());
    let ws_att = json!({"name":"attachment_add","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{"mode":{"enum":["managed","external_reference"]}}}});
    let no_ws_att = json!({"name":"attachment_add","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{"mode":{"enum":["managed"]}}}});
    let ws_imp = json!({"name":"import_preview","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{"path":{"type":"string"},"staged_upload":{"type":"string"}}}});
    let no_ws_imp = json!({"name":"import_preview","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{"staged_upload":{"type":"string"}}}});
    let v1 = vec![
        json!({"name":"work_submit","description":"v1","annotations":{"readOnlyHint":false}}),
        ws_att.clone(),
        ws_imp.clone(),
        json!({"name":"task_get","description":"v1","annotations":{"readOnlyHint":true}}),
        json!({"name":"removed_write_tool","annotations":{"readOnlyHint":false}}),
        json!({"name":"work_source_capture","annotations":{"readOnlyHint":false}}),
    ];
    catalogs.remember(WORKSPACE, v1);
    let v2 = vec![
        json!({"name":"work_submit","description":"v2","annotations":{"readOnlyHint":false}}),
        no_ws_att,
        no_ws_imp,
        json!({"name":"task_get","description":"v2","annotations":{"readOnlyHint":true}}),
        json!({"name":"added_tool","annotations":{"readOnlyHint":true}}),
    ];
    let own =
        catalogs.remember_with_mode(WORKSPACE, v2.clone(), super::CatalogMode::PreserveCapture);
    assert_eq!(*own, v2);
    let reopened = Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE);
    let by_name = |name: &str| reopened.iter().find(|t| t["name"] == name).cloned();
    assert_eq!(by_name("work_submit").unwrap()["description"], "v2");
    assert_eq!(by_name("task_get").unwrap()["description"], "v2");
    assert!(by_name("added_tool").is_some() && by_name("removed_write_tool").is_none());
    assert_eq!(by_name("attachment_add").unwrap(), ws_att);
    assert_eq!(by_name("import_preview").unwrap(), ws_imp);
    assert!(by_name("work_source_capture").is_some());
}
#[test]
fn read_private_enforces_no_follow_regular_file_mode_and_size_bound() {
    let dir = Dir::new();
    let (uid, real, link, sub) = (dir.uid(), dir.0.join("r"), dir.0.join("l"), dir.0.join("d"));
    write_private(&dir.0, "r", b"123456").unwrap();
    fs::create_dir(&sub).unwrap();
    #[cfg(unix)]
    {
        symlink(&real, &link).unwrap();
        fs::set_permissions(&sub, Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&sub)
            .status()
            .unwrap();
        assert!(st.success());
    }
    for bad in [&link, &sub] {
        assert_eq!(
            read_private(bad, uid, 64).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }
    #[cfg(unix)]
    fs::set_permissions(&sub, Permissions::from_mode(0o700)).unwrap();
    #[cfg(windows)]
    let _ = fs::remove_dir(&link);
    assert_eq!(read_private(&real, uid, 6).unwrap(), b"123456");
    assert_eq!(
        read_private(&real, uid, 5).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(
        read_private(&dir.0.join("no"), uid, 64).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}
