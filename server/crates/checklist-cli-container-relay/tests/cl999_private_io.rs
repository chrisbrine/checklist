//! Regression tests for `write_private` UUID temp files, cleanup, concurrency, and `O_NOFOLLOW`.

use checklist_cli_container_relay::{Catalogs, write_private};
use serde_json::json;
use std::{
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
    sync::Arc,
};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl999-priv-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }

    fn uid(&self) -> u32 {
        fs::metadata(&self.0).unwrap().uid()
    }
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
    let real = dir.0.join("real.json");
    let body = serde_json::to_vec(&json!({"/ws": [{"name": "ok"}]})).unwrap();
    write_private(&dir.0, "real.json", &body).unwrap();
    symlink(&real, dir.0.join("catalog.json")).unwrap();
    assert!(Catalogs::open(&dir.0, dir.uid()).get("/ws").is_empty());
}
