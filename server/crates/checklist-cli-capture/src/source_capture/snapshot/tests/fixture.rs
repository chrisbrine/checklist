//! Shared Git repository fixture helpers for source-capture snapshot tests.

use crate::source_capture::{git::Git, paths::open_git_root as open_root, snapshot::sha, workspace::identity};
use checklist_client::commands::BrokerBinding;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

pub(super) fn create_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let t = checklist_client::transport::win32::fs::strip_verbatim(target);
        let l = checklist_client::transport::win32::fs::strip_verbatim(link);
        let st = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&l)
            .arg(&t)
            .status()
            .unwrap();
        assert!(st.success(), "mklink /J {} -> {}", l.display(), t.display());
    }
}

pub(super) fn git_command(dir: &Path) -> Command {
    let git = Git::select().unwrap();
    let mut cmd = Command::new(git.path());
    cmd.env_clear();
    #[cfg(windows)]
    for key in ["SYSTEMROOT", "WINDIR", "COMSPEC", "TEMP", "TMP", "PATH"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "user.name=Fixture",
        ])
        .current_dir(dir);
    cmd
}

pub(super) struct Fixture {
    pub(super) base: PathBuf,
    pub(super) repo: PathBuf,
    #[cfg(unix)]
    trash: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let (parent, _trash) = crate::fixture_folders();
        #[cfg(windows)]
        let parent = checklist_client::transport::win32::fs::strip_verbatim(&parent);
        let base = parent.join(format!("checklist-6d-{}", Uuid::new_v4()));
        let repo = base.join("repo");
        fs::create_dir(&base).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&repo).unwrap();
        Self {
            base,
            repo,
            #[cfg(unix)]
            trash: _trash,
        }
    }

    pub(super) fn git(&self, args: &[&str]) {
        let exit = git_command(&self.repo).args(args).output().unwrap();
        assert!(
            exit.status.success(),
            "fixture git: {}",
            String::from_utf8_lossy(&exit.stderr)
        );
    }

    pub(super) fn put(&self, path: &str, bytes: &[u8]) {
        let file = self.repo.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }

    pub(super) fn setup(&self) {
        self.git(&["init", "-q"]);
        self.put(".gitignore", b"private.txt\n");
        self.put("tracked.txt", b"head bytes\n");
        self.put("staged-delete.txt", b"retired content\n");
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "synthetic"]);
        self.put("tracked.txt", b"index bytes\n");
        self.git(&["add", "tracked.txt"]);
        self.put("tracked.txt", b"dirty workspace bytes\n");
        self.git(&["update-index", "--force-remove", "staged-delete.txt"]);
        fs::rename(
            self.repo.join("staged-delete.txt"),
            self.base.join("staged-delete.txt"),
        )
        .unwrap();
        self.put("extra.txt", b"untracked bytes\n");
        self.put(
            "manual/rules.md",
            b"instructions from the captured regular file\n",
        );
        self.put("private.txt", b"ignored synthetic bytes\n");
        #[cfg(unix)]
        {
            fs::set_permissions(
                self.repo.join("tracked.txt"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            symlink("manual/rules.md", self.repo.join("rules-link")).unwrap();
            symlink("rules-link", self.repo.join("AGENTS.md")).unwrap();
        }
        #[cfg(windows)]
        self.put("AGENTS.md", b"instructions from regular file\n");
    }

    pub(super) fn binding(&self) -> BrokerBinding {
        let pin = identity(&open_root(&self.repo).unwrap()).unwrap();
        let root = sha(&serde_jcs::to_vec(&(
            "checklist-cli-workspace-v1",
            "fixture-root",
            pin.0.to_string(),
            pin.1.to_string(),
        ))
        .unwrap());
        BrokerBinding {
            workspace_id: "workspace-fixture".into(),
            root_ref: "fixture-root".into(),
            root_fingerprint: serde_json::from_value(json!(root)).unwrap(),
            provider: "codex".into(),
            binding_scope: "codex_cli".into(),
            native_installation: "fixture-provider".into(),
            conversation: "d1577c57-35a9-4ef9-b635-9227ff276f77".into(),
            subagent: None,
            parent_session: None,
            roles: ["worker".into()].into(),
            capabilities: ["work_submit".into()].into(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        #[cfg(unix)]
        fs::rename(&self.base, self.trash.join(self.base.file_name().unwrap()))
            .expect("move owned fixture to Trash");
        #[cfg(windows)]
        let _ = fs::remove_dir_all(&self.base);
    }
}

pub(super) fn catalog(bytes: &[u8]) -> (&[u8], Value) {
    let length = u64::from_be_bytes(bytes[bytes.len() - 8..].try_into().unwrap()) as usize;
    let offset = bytes.len() - 8 - length;
    let catalog = &bytes[offset..bytes.len() - 8];
    (catalog, serde_json::from_slice(catalog).unwrap())
}
