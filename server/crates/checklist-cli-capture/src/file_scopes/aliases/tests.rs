use super::super::*;
use std::{fs, os::unix::fs::symlink, time::Duration};

#[test]
fn file_scope_resolves_contained_absolute_provider_aliases() {
    let fixture = AliasFixture::new();
    let root = fixture.path.join("root");
    let provider_path = "/workspaces/provider-root";
    let (host, provider) = seed_aliases(&root, provider_path);
    let mounts = Path::new("/proc/self/mountinfo");
    let context = build_resolution(
        (&host, &provider, &root),
        provider_path,
        mounts,
        "/physical/root",
    );
    assert_eq!(
        canonical_path(&context, Path::new("actual/linked")).unwrap(),
        root.join("actual/note")
    );
    let files =
        RequestedFile::parse_list(&serde_json::json!([{"path":"alias/note","access":"write"}]))
            .unwrap();
    let scopes = context.confirm(&files, false, mounts).unwrap();
    assert_eq!(scopes[0].canonical_path, "/physical/root/actual/note");
    assert!(canonical_path(&context, Path::new("external/path")).is_err());
    assert!(canonical_path(&context, Path::new("dangling")).is_err());
}

fn seed_aliases(root: &Path, provider_path: &str) -> (File, OwnedFd) {
    fs::create_dir_all(root.join("actual")).unwrap();
    fs::write(root.join("actual/note"), "fixture").unwrap();
    symlink(format!("{provider_path}/actual"), root.join("alias")).unwrap();
    symlink("../alias/note", root.join("actual/linked")).unwrap();
    symlink("/workspaces/elsewhere", root.join("external")).unwrap();
    symlink(format!("{provider_path}/missing"), root.join("dangling")).unwrap();
    let host = File::open(root).unwrap();
    let provider = host.try_clone().unwrap().into();
    (host, provider)
}

fn build_resolution<'a>(
    (host, provider, root): (&'a File, &'a OwnedFd, &'a Path),
    provider_path: &'a str,
    provider_mountinfo: &'a Path,
    physical: &str,
) -> Resolution<'a> {
    let host_table = Path::new("/proc/self/mountinfo");
    Resolution {
        roots: Roots {
            host,
            provider,
            host_path: path_text(root).unwrap(),
            provider_path,
            provider_mountinfo,
        },
        host_mounts: MountLayout::read(host_table).unwrap(),
        provider_mounts: MountLayout::read(provider_mountinfo).unwrap(),
        physical_root: PathBuf::from(physical),
        storage: "fixture".into(),
        deadline: Instant::now() + Duration::from_secs(5),
    }
}

#[test]
fn canonical_host_paths_round_trip_and_refuse_escapes_and_shadows() {
    let fixture = AliasFixture::new();
    let root = fixture.path.join("darklord");
    let provider_path = "/workspaces/darklord";
    let physical = "/srv/ai/workspaces/darklord";
    let (host, provider) = seed_aliases(&root, provider_path);
    fs::create_dir_all(root.join("src/vendor")).unwrap();
    fs::write(root.join("src/new.rs"), "fixture").unwrap();
    fs::write(root.join("src/vendor/inner.rs"), "fixture").unwrap();
    symlink("/etc/passwd", root.join("host_escape")).unwrap();
    symlink("../../outside", root.join("rel_escape")).unwrap();
    symlink(format!("{physical}/actual"), root.join("host_alias")).unwrap();
    let mounts = Path::new("/proc/self/mountinfo");
    let context = build_resolution((&host, &provider, &root), provider_path, mounts, physical);
    assert_round_trip_success(&context, mounts, physical);
    assert_round_trip_refusals(&context, mounts, physical);
    assert_canonical_shadow_refusal(&fixture.path, (&host, &provider, &root), physical);
}

fn assert_round_trip_success(context: &Resolution<'_>, mounts: &Path, physical: &str) {
    let claimed = RequestedFile::parse_list(&serde_json::json!([
        {"path": "actual/note", "access": "write"},
        {"path": "actual/linked", "access": "read"}
    ]))
    .unwrap();
    let first = context.confirm(&claimed, false, mounts).unwrap();
    assert_eq!(first[0].canonical_path, format!("{physical}/actual/note"));
    assert_eq!(first[1].declared_path, format!("{physical}/actual/linked"));

    let adjusted = RequestedFile::parse_list(&serde_json::json!([
        {"path": first[0].canonical_path, "access": "write"},
        {"path": "src/new.rs", "access": "write"},
        {"path": "/workspaces/darklord/actual/linked", "access": "read"},
        {"path": first[1].declared_path, "access": "read"}
    ]))
    .unwrap();
    let second = context.confirm(&adjusted, false, mounts).unwrap();
    assert_eq!(second[0], first[0]);
    assert_eq!(second[1].canonical_path, format!("{physical}/src/new.rs"));
    assert_eq!(second[2], first[1]);
    assert_eq!(second[3], first[1]);

    let root_req =
        RequestedFile::parse_list(&serde_json::json!([{"path": physical, "access": "read"}]))
            .unwrap();
    let root_scope = context.confirm(&root_req, false, mounts).unwrap();
    assert_eq!(root_scope[0].canonical_path, physical);
    assert_eq!(root_scope[0].declared_path, physical);
}

fn assert_round_trip_refusals(context: &Resolution<'_>, mounts: &Path, physical: &str) {
    for (path, expected) in [
        (
            format!("{physical}-other/actual/note"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            "/srv/ai/workspaces/other/actual/note".into(),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            "/workspaces/darklord-other/actual/note".into(),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        ("/etc/passwd".into(), "FILE_SCOPE_OUTSIDE_WORKSPACE"),
        (
            format!("{physical}/../darklord/actual/note"),
            "FILE_SCOPE_INVALID_PATH",
        ),
        (
            format!("{physical}/external/path"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            format!("{physical}/host_escape"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            format!("{physical}/host_alias/note"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (format!("{physical}/rel_escape"), "FILE_ACCESS_REQUIRED"),
        (format!("{physical}/dangling"), "FILE_ACCESS_REQUIRED"),
    ] {
        let req =
            RequestedFile::parse_list(&serde_json::json!([{"path": path, "access": "write"}]))
                .unwrap();
        let err = context.confirm(&req, false, mounts).unwrap_err();
        assert_eq!(err.to_string(), expected, "{path}");
    }
}

fn assert_canonical_shadow_refusal(dir: &Path, roots: (&File, &OwnedFd, &Path), physical: &str) {
    let shadow_table = dir.join("provider-shadow.mountinfo");
    fs::write(
        &shadow_table,
        format!(
            "10 1 8:2 {physical} /workspaces/darklord rw - ext4 /dev/test rw\n\
             11 10 8:3 /foreign /workspaces/darklord/src/vendor rw - ext4 /dev/test2 rw\n"
        ),
    )
    .unwrap();
    let host_table = Path::new("/proc/self/mountinfo");
    let context = build_resolution(roots, "/workspaces/darklord", &shadow_table, physical);
    for blocked in [
        format!("{physical}/src/vendor/inner.rs"),
        format!("{physical}/src/vendor"),
        format!("{physical}/src"),
        physical.to_owned(),
    ] {
        let req =
            RequestedFile::parse_list(&serde_json::json!([{"path": blocked, "access": "write"}]))
                .unwrap();
        let err = context.confirm(&req, false, host_table).unwrap_err();
        assert_eq!(err.to_string(), "FILE_ACCESS_REQUIRED", "{blocked}");
    }
    let allowed = RequestedFile::parse_list(&serde_json::json!([
        {"path": format!("{physical}/actual/note"), "access": "write"}
    ]))
    .unwrap();
    let scopes = context.confirm(&allowed, false, host_table).unwrap();
    assert_eq!(scopes[0].canonical_path, format!("{physical}/actual/note"));
}

struct AliasFixture {
    path: PathBuf,
    trash: PathBuf,
}

impl AliasFixture {
    fn new() -> Self {
        let (parent, trash) = crate::fixture_folders();
        let path = parent.join(format!("checklist-file-scope-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self { path, trash }
    }
}

impl Drop for AliasFixture {
    fn drop(&mut self) {
        let name = self.path.file_name().unwrap();
        fs::rename(&self.path, self.trash.join(name)).expect("move owned scope fixture to Trash");
    }
}
