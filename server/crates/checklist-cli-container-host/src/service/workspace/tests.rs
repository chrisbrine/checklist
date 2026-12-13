use super::*;
use crate::{admission::ProviderKind, container::LiveContainer, procfs::Stat};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink};
use uuid::Uuid;

#[test]
fn verified_folder_enables_capture_only_for_the_resolved_binding() {
    let fixture = Fixture::new();
    let path = "/workspaces/unapproved";
    let local = fixture.dir.join("workspaces/unapproved");
    fs::create_dir_all(local.join("nested")).unwrap();
    symlink(&local, fixture.dir.join("workspaces/alias")).unwrap();
    let identity = dir_identity(&fixture.dir, path).unwrap();
    let mut cwd = Cwd {
        root: fixture.dir.clone(),
        dir: Directory {
            path: path.into(),
            identity,
        },
    };
    let folder = cwd.folder(&fixture.live.id).unwrap();
    let workspace = Workspace::new(&cwd, ("/workspaces/a", (1, 2)), None, false);
    assert_eq!(workspace.capture_root(), None);
    let selected = workspace.bound_folder(folder);
    assert_eq!(selected.capture_root(), Some((path, identity)));
    assert!(selected.git_capture_allowed());

    for invalid in [
        "/workspaces",
        "/workspaces/unapproved/nested",
        "/workspaces/alias",
        "/outside",
    ] {
        cwd.dir.path = invalid.into();
        assert!(cwd.folder(&fixture.live.id).is_err(), "{invalid}");
    }
    cwd.dir.path = path.into();
    fs::rename(&local, local.with_extension("moved")).unwrap();
    fs::create_dir(&local).unwrap();
    assert!(cwd.folder(&fixture.live.id).is_err());
}

struct Fixture {
    dir: std::path::PathBuf,
    live: LiveContainer,
    issuer: Issuer,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-app-server-{}", Uuid::new_v4()));
        for path in [
            "workspaces/a",
            "workspaces/b",
            "codex/sessions",
            "40/fd",
            "41/fd",
            "42/fd",
        ] {
            fs::create_dir_all(dir.join(path)).unwrap();
        }
        let mut fixture = Self {
            issuer: Issuer {
                name: "synthetic".into(),
                container: "synthetic".into(),
                provider: ProviderKind::Codex,
                workspaces: ["workspaces/a", "workspaces/b"]
                    .map(|path| dir.join(path).to_str().unwrap().to_owned())
                    .to_vec(),
                codex_shared_app_server: true,
            },
            live: LiveContainer {
                name: "synthetic".into(),
                id: "a".repeat(64),
                pid_namespace: "pid:[1]".into(),
                mount_namespace: "mnt:[2]".into(),
                net_namespace: "net:[3]".into(),
            },
            dir,
        };
        fixture.process(40, 1, "workspaces");
        fixture.process(41, 40, "workspaces/a");
        fixture.process(42, 40, "workspaces/b");
        fixture
    }

    fn process(&mut self, pid: i32, ppid: i32, cwd: &str) {
        let process = self.dir.join(pid.to_string());
        symlink("/", process.join("root")).unwrap();
        symlink(self.dir.join(cwd), process.join("cwd")).unwrap();
        symlink("/bin/sh", process.join("exe")).unwrap();
        fs::write(process.join("cmdline"), b"codex\0app-server\0").unwrap();
        fs::write(
            process.join("environ"),
            format!("CODEX_HOME={}/codex\0", self.dir.display()),
        )
        .unwrap();
        fs::write(
            process.join("stat"),
            format!("{pid} (codex) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {pid} 1 1"),
        )
        .unwrap();
    }

    fn route(&self, shim: i32) -> Result<Option<Workspace>, Refusal> {
        let admission = Admission {
            container: &self.live,
            provider: self.issuer.provider,
            shim: pinned(shim, 40),
            parent: pinned(40, 1),
        };
        select(&self.dir, &admission, &self.issuer)
    }

    fn hold(&self, fd: &str, name: Uuid, id: Uuid, root: usize) -> std::path::PathBuf {
        let label = fd.replace('/', "-");
        let path = self
            .dir
            .join(format!("codex/sessions/rollout-{label}-{name}.jsonl"));
        let cwd = &self.issuer.workspaces[root];
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}})
            ),
        )
        .unwrap();
        symlink(&path, self.dir.join(fd)).unwrap();
        path
    }
}

fn pinned(pid: i32, ppid: i32) -> (i32, Stat) {
    (
        pid,
        Stat {
            ppid,
            start: pid as u64,
        },
    )
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn check(workspace: &Workspace, thread: Uuid) -> Result<(), Refusal> {
    workspace.shared.as_ref().unwrap().check(thread)
}

#[test]
fn launch_mode_defaults_to_refusal_and_matches_only_one_root() {
    let mut fixture = Fixture::new();
    fixture.issuer.codex_shared_app_server = false;
    assert_eq!(
        fixture.route(41).err(),
        Some(Refusal::CodexSharedModeDisabled)
    );
    fixture.issuer.codex_shared_app_server = true;
    assert_eq!(
        fixture.route(41).unwrap().unwrap().path,
        fixture.issuer.workspaces[0]
    );
    assert_eq!(
        fixture.route(42).unwrap().unwrap().path,
        fixture.issuer.workspaces[1]
    );
    fixture
        .issuer
        .workspaces
        .push(fixture.issuer.workspaces[0].clone());
    assert_eq!(fixture.route(41).err(), Some(Refusal::NoWorkspace));
}

#[test]
fn parent_in_root_a_cannot_take_the_direct_route_for_shim_in_root_b() {
    let mut fixture = Fixture::new();
    point(
        &fixture.dir.join("40/cwd"),
        &fixture.dir.join("workspaces/a"),
    );
    for command in [
        b"codex\0app-server\0".as_slice(),
        b"codex\0--model\0exec\0app-server\0",
        b"codex\0remote-control\0",
        b"codex\0-c\0model=example\0remote-control\0--no-daemon\0",
        b"codex\0agents\0--no-daemon\0",
        b"codex\0--image\0fixture.png\0exec\0",
        b"codex\0",
        b"codex\0--no-daemon\0",
    ] {
        fs::write(fixture.dir.join("40/cmdline"), command).unwrap();
        fixture.issuer.codex_shared_app_server = true;
        let workspace = fixture.route(42).unwrap().unwrap();
        assert_eq!(workspace.path, fixture.issuer.workspaces[1]);
        assert!(workspace.shared.is_some());
        fixture.issuer.codex_shared_app_server = false;
        assert_eq!(
            fixture.route(42).err().unwrap().code(),
            "CODEX_SHARED_MODE_DISABLED"
        );
    }
}

#[test]
fn a_truncated_command_cannot_take_the_direct_route() {
    let fixture = Fixture::new();
    point(
        &fixture.dir.join("40/cwd"),
        &fixture.dir.join("workspaces/a"),
    );
    let command = format!("codex\0--model\0{}\0app-server\0", "x".repeat(4_096));
    fs::write(fixture.dir.join("40/cmdline"), command).unwrap();
    assert_eq!(fixture.route(42).err(), Some(Refusal::Unavailable));
}

#[test]
fn outside_shim_uses_fallback_and_direct_commands_keep_the_provider_cwd() {
    let mut fixture = Fixture::new();
    point(&fixture.dir.join("41/cwd"), &fixture.dir.join("codex"));
    assert!(!fixture.route(41).unwrap().unwrap().repo_bound);
    fs::write(fixture.dir.join("40/cmdline"), b"codex\0exec\0").unwrap();
    assert!(!fixture.route(41).unwrap().unwrap().repo_bound);
    point(
        &fixture.dir.join("40/cwd"),
        &fixture.dir.join("workspaces/a"),
    );
    fixture.issuer.codex_shared_app_server = false;
    for command in [
        b"codex\0exec\0".as_slice(),
        b"codex\0--strict-config\0-m\0app-server\0e\0",
        b"codex\0--strict-config\0-mapp-server\0--config=x=1\0exec\0app-server\0",
        b"codex\0-m\0example\0exec\0remote-control\0",
        b"codex\0exec\0agents\0",
        b"codex\0--cloud\0--env\0fixture\0exec\0",
        b"codex\0--remote\0ws://127.0.0.1:1\0--remote-auth-token-env=FIXTURE\0exec\0",
        b"codex\0--strict-config\0review\0--uncommitted\0",
    ] {
        fs::write(fixture.dir.join("40/cmdline"), command).unwrap();
        let workspace = fixture.route(42).unwrap().unwrap();
        assert_eq!(workspace.path, fixture.issuer.workspaces[0]);
        assert!(workspace.shared.is_none());
    }
}

#[test]
fn claude_uses_the_provider_cwd_without_codex_classification() {
    let mut fixture = Fixture::new();
    fixture.issuer.provider = ProviderKind::Claude;
    fixture.issuer.codex_shared_app_server = false;
    assert!(!fixture.route(41).unwrap().unwrap().repo_bound);
    point(
        &fixture.dir.join("40/cwd"),
        &fixture.dir.join("workspaces/a"),
    );
    fs::remove_file(fixture.dir.join("40/cmdline")).unwrap();
    let workspace = fixture.route(42).unwrap().unwrap();
    assert_eq!(workspace.path, fixture.issuer.workspaces[0]);
    assert!(workspace.shared.is_none());
}

#[test]
fn symlink_roots_cannot_grant_access_and_replacement_fences_the_binding() {
    let mut fixture = Fixture::new();
    let alias = fixture.dir.join("workspaces/alias");
    let root = fixture.dir.join("workspaces/a");
    symlink(&root, &alias).unwrap();
    fixture.issuer.workspaces = vec![alias.to_str().unwrap().to_owned()];
    assert_eq!(fixture.route(41).err(), Some(Refusal::NoWorkspace));
    fixture.issuer.workspaces = vec![root.to_str().unwrap().to_owned()];
    let workspace = fixture.route(41).unwrap().unwrap();
    let moved = fixture.dir.join("workspaces/moved");
    fs::rename(&root, &moved).unwrap();
    point(&fixture.dir.join("41/cwd"), &moved);
    fs::create_dir(&root).unwrap();
    assert_eq!(
        check(&workspace, Uuid::new_v4()),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

#[test]
fn one_parent_proves_each_thread_only_in_its_own_root() {
    let fixture = Fixture::new();
    let [a, a2, b] = std::array::from_fn(|_| Uuid::new_v4());
    let shim_a = fixture.route(41).unwrap().unwrap();
    let shim_b = fixture.route(42).unwrap().unwrap();
    fixture.hold("40/fd/10", a, a, 0);
    fixture.hold("40/fd/11", b, b, 1);
    fixture.hold("40/fd/12", a2, a2, 0);
    assert_eq!(check(&shim_a, a), Ok(()));
    assert_eq!(check(&shim_a, a2), Ok(()));
    assert_eq!(check(&shim_b, b), Ok(()));
    assert_eq!(check(&shim_a, b), Err(Refusal::CodexWorkspaceMismatch));
    assert_eq!(check(&shim_b, a), Err(Refusal::CodexWorkspaceMismatch));
}

#[test]
fn fresh_foreign_wrong_and_ambiguous_rollouts_refuse() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let shim = fixture.route(41).unwrap().unwrap();
    assert_eq!(check(&shim, thread), Err(Refusal::CodexRolloutMissing));
    fixture.hold("42/fd/10", thread, thread, 0);
    assert_eq!(check(&shim, thread), Err(Refusal::CodexRolloutMissing));
    fixture.hold("40/fd/10", thread, Uuid::new_v4(), 0);
    assert_eq!(check(&shim, thread), Err(Refusal::CodexRolloutUnproven));
    fixture.hold("40/fd/11", thread, thread, 0);
    fs::remove_file(fixture.dir.join("40/fd/10")).unwrap();
    fixture.hold("40/fd/12", thread, thread, 0);
    assert_eq!(check(&shim, thread), Err(Refusal::AmbiguousSession));
}

#[test]
fn latest_turn_wins_and_changed_process_generation_fences_the_binding() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let shim = fixture.route(41).unwrap().unwrap();
    let other_shim = fixture.route(42).unwrap().unwrap();
    let path = fixture.hold("40/fd/10", thread, thread, 0);
    assert_eq!(check(&shim, thread), Ok(()));
    assert_eq!(
        check(&other_shim, thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
    turn(&path, json!(fixture.issuer.workspaces[1]));
    assert_eq!(check(&shim, thread), Err(Refusal::CodexWorkspaceMismatch));
    assert_eq!(check(&other_shim, thread), Ok(()));
    turn(&path, json!(fixture.issuer.workspaces[0]));
    assert_eq!(check(&shim, thread), Ok(()));
    let stat = fixture.dir.join("40/stat");
    let updated = fs::read_to_string(&stat)
        .unwrap()
        .replace("0 40 1 1", "0 99 1 1");
    fs::write(stat, updated).unwrap();
    assert_eq!(check(&shim, thread), Err(Refusal::UnknownProcess));
}

#[test]
fn contained_path_and_held_descriptor_must_agree() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let parent = Process::new(&fixture.dir, 40);
    let workspace = &fixture.issuer.workspaces[0];
    let path = fixture.hold("40/fd/10", thread, thread, 0);
    let other_root = fixture.dir.join("other-root");
    let replica = other_root.join(path.strip_prefix("/").unwrap());
    fs::create_dir_all(replica.parent().unwrap()).unwrap();
    fs::copy(&path, &replica).unwrap();
    point(&fixture.dir.join("40/root"), &other_root);
    assert_eq!(
        crate::conversation::codex_workspace::prove(&parent, thread, &[workspace]),
        Err(Refusal::CodexRolloutUnproven)
    );
    fs::remove_file(&replica).unwrap();
    symlink(&path, &replica).unwrap();
    assert_eq!(
        crate::conversation::codex_workspace::prove(&parent, thread, &[workspace]),
        Err(Refusal::CodexRolloutUnproven)
    );
}

#[test]
fn read_only_ancestor_matching_verifies_subdir_and_rejects_deleted_or_symlink() {
    let mut fixture = Fixture::new();
    let subdir = fixture.dir.join("workspaces/a/tools/sub");
    fs::create_dir_all(&subdir).unwrap();
    point(&fixture.dir.join("41/cwd"), &subdir);
    let shim = Process::new(&fixture.dir, 41);
    let matched =
        super::super::read_only::workspace_by_prefix(&Cwd::read(&shim).unwrap(), &fixture.issuer)
            .unwrap()
            .unwrap();
    assert_eq!(matched.path, fixture.issuer.workspaces[0]);
    // Symlinked leaf subdirectory inside the workspace is refused by RESOLVE_NO_SYMLINKS.
    let link_sub = fixture.dir.join("workspaces/a/linked-sub");
    symlink(&subdir, &link_sub).unwrap();
    point(&fixture.dir.join("41/cwd"), &link_sub);
    assert!(
        super::super::read_only::workspace_by_prefix(&Cwd::read(&shim).unwrap(), &fixture.issuer)
            .unwrap()
            .is_none()
    );
    // Deleted directory path text (simulated) cannot pass open_at + identity match.
    let deleted = fixture.dir.join("workspaces/a/tools/gone (deleted)");
    point(&fixture.dir.join("41/cwd"), &deleted);
    assert!(Cwd::read(&shim).is_err());
    // Outside directory is rejected.
    point(&fixture.dir.join("41/cwd"), &fixture.dir.join("codex"));
    assert!(
        super::super::read_only::workspace_by_prefix(&Cwd::read(&shim).unwrap(), &fixture.issuer)
            .unwrap()
            .is_none()
    );
    // Symlinked workspace root is rejected.
    let alias = fixture.dir.join("workspaces/alias");
    symlink(fixture.dir.join("workspaces/a"), &alias).unwrap();
    fixture.issuer.workspaces = vec![alias.to_str().unwrap().to_owned()];
    point(&fixture.dir.join("41/cwd"), &subdir);
    assert!(
        super::super::read_only::workspace_by_prefix(&Cwd::read(&shim).unwrap(), &fixture.issuer)
            .unwrap()
            .is_none()
    );
}

fn point(link: &Path, path: &Path) {
    fs::remove_file(link).unwrap();
    symlink(path, link).unwrap();
}

fn turn(path: &Path, cwd: Value) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"turn_context","payload":{"cwd":cwd}})
    )
    .unwrap();
}

mod routes;
