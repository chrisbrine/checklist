//! Regression tests for `write_private` UUID temp files, cleanup, concurrency, and `O_NOFOLLOW`.

use checklist_cli_container_relay::{Catalogs, write_private};
use serde_json::json;
#[cfg(unix)]
use std::{
    fs::Permissions,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
};
use std::{fs, path::PathBuf, sync::Arc};
use uuid::Uuid;

struct TempDir(PathBuf);

fn init_private_dir(path: &std::path::Path) {
    #[cfg(unix)]
    {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    checklist_client::transport::win32::dacl::create_private_dir(path).unwrap();
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("cl999-priv-{}", Uuid::new_v4()));
        init_private_dir(&path);
        Self(path)
    }

    #[cfg(unix)]
    fn uid(&self) -> u32 { fs::metadata(&self.0).unwrap().uid() }
    #[cfg(windows)]
    fn uid(&self) -> u32 { 0 }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spawn_writer(root: Arc<PathBuf>, body: String) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for _ in 0..8 {
            write_private(&root, "shared.json", body.as_bytes()).unwrap();
        }
    })
}

#[test]
fn write_private_uses_unique_temp_cleans_up_on_error_and_handles_concurrency() {
    let dir = TempDir::new();
    let victim = dir.0.join("victim");
    #[cfg(unix)]
    symlink(&victim, dir.0.join("catalog.json.next")).unwrap();
    let body = serde_json::to_vec(&json!({"/ws": [{"name": "ok"}]})).unwrap();
    write_private(&dir.0, "catalog.json", &body).unwrap();
    assert!(!victim.exists(), "write_private must never touch .next");
    assert_eq!(Catalogs::open(&dir.0, dir.uid()).get("/ws").len(), 1);

    let blocker = dir.0.join("blocked");
    fs::create_dir(&blocker).unwrap();
    fs::write(blocker.join("keep"), b"x").unwrap();
    assert!(write_private(&dir.0, "blocked", b"data").is_err());
    let leftovers: Vec<_> = fs::read_dir(&dir.0)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".blocked."))
        .collect();
    assert!(leftovers.is_empty(), "failed write_private left temp files");

    let root = Arc::new(dir.0.clone());
    let handles: Vec<_> = (0..8)
        .map(|i| spawn_writer(Arc::clone(&root), format!("writer-{i:02}")))
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let final_bytes = fs::read(dir.0.join("shared.json")).unwrap();
    assert!(final_bytes.starts_with(b"writer-"));
}

#[test]
fn catalogs_open_refuses_symlink_via_o_nofollow() {
    let dir = TempDir::new();
    let body = serde_json::to_vec(&json!({"/ws": [{"name": "ok"}]})).unwrap();
    write_private(&dir.0, "real.json", &body).unwrap();
    #[cfg(unix)]
    symlink(dir.0.join("real.json"), dir.0.join("catalog.json")).unwrap();
    #[cfg(windows)]
    {
        let sub = dir.0.join("real-dir");
        fs::create_dir(&sub).unwrap();
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.0.join("catalog.json"))
            .arg(&sub)
            .status()
            .unwrap();
        assert!(st.success());
    }
    assert!(Catalogs::open(&dir.0, dir.uid()).get("/ws").is_empty());
    #[cfg(windows)]
    let _ = fs::remove_dir(dir.0.join("catalog.json"));
}
