use super::*;

#[test]
fn resolve_live_mounts_with_pinned_directories() {
    for path in [
        std::env::temp_dir(),
        PathBuf::from("/dev/shm"),
        PathBuf::from("/tmp"),
    ] {
        if path.is_dir() {
            check_mount(&path.canonicalize().unwrap());
        }
    }
}

fn check_mount(path: &Path) {
    let root = path_text(path).unwrap();
    let directory = File::open(path).unwrap();
    let host = File::from(open_at(directory.as_fd(), ".", libc::O_PATH, RESOLVE).unwrap());
    let provider = directory.into();
    let roots = Roots {
        host: &host,
        provider: &provider,
        host_path: root,
        provider_path: root,
        provider_mountinfo: Path::new("/proc/self/mountinfo"),
    };
    let name = format!("future-{}", uuid::Uuid::new_v4());
    let files = RequestedFile::parse_list(&serde_json::json!([
        {"path": name, "access": "write"}
    ]))
    .unwrap();
    let result = resolve(
        roots,
        &files,
        false,
        Instant::now() + std::time::Duration::from_secs(5),
    );
    let kind = i128::from(mount_layout::filesystem(&host).unwrap().f_type);
    let supported = [
        libc::XFS_SUPER_MAGIC,
        libc::BTRFS_SUPER_MAGIC,
        libc::EXT4_SUPER_MAGIC,
        libc::F2FS_SUPER_MAGIC,
        libc::TMPFS_MAGIC,
    ];
    if !supported.into_iter().any(|magic| i128::from(magic) == kind) {
        // For example, /tmp can sit on an unverified container overlay.
        assert_eq!(
            result.err().unwrap().to_string(),
            "FILE_SCOPE_CASE_UNVERIFIED"
        );
        return;
    }
    let result = result.unwrap();
    assert!(checklist_domain::authority::fleet_workspace_storage(
        &result.storage
    ));
    assert_eq!(result.files[0].storage_id, result.storage);
    assert_eq!(
        Path::new(&result.files[0].canonical_path),
        Path::new(&result.root).join(name)
    );
}

#[test]
fn file_scope_resolver_compares_both_namespace_entries() {
    let directory = File::open(".").unwrap();
    let foreign: OwnedFd = File::open("src").unwrap().into();
    let root = std::env::current_dir().unwrap();
    let root = path_text(&root).unwrap();
    let mounts = Path::new("/proc/self/mountinfo");
    let roots = |provider| Roots {
        host: &directory,
        provider,
        host_path: root,
        provider_path: root,
        provider_mountinfo: mounts,
    };
    let context = |provider| Resolution {
        roots: roots(provider),
        host_mounts: MountLayout::read(mounts).unwrap(),
        provider_mounts: MountLayout::read(mounts).unwrap(),
        physical_root: root.into(),
        storage: "test".into(),
        deadline: Instant::now() + std::time::Duration::from_secs(5),
    };
    let same = directory.try_clone().unwrap().into();
    assert!(
        context(&same)
            .open_pair("Cargo.toml", libc::O_PATH)
            .unwrap()
            .is_some()
    );
    assert!(
        context(&foreign)
            .open_pair("Cargo.toml", libc::O_PATH)
            .is_err()
    );
    let mut expired = context(&same);
    expired.deadline = Instant::now();
    assert_eq!(
        expired
            .open_pair("Cargo.toml", libc::O_PATH)
            .unwrap_err()
            .to_string(),
        "FILE_SCOPE_TIMEOUT"
    );
}

#[test]
fn file_scope_selectors_distinguish_outside_paths_from_invalid_segments() {
    let root = "/approved";
    assert_eq!(
        relative(root, "/approved/src/lib.rs").unwrap(),
        "src/lib.rs"
    );
    for path in ["/other/file", "/approved-copy/file"] {
        assert_eq!(
            relative(root, path).unwrap_err().to_string(),
            "FILE_SCOPE_OUTSIDE_WORKSPACE"
        );
    }
    for path in [
        "../file",
        "/approved/../file",
        ".",
        "src/./lib.rs",
        "src//file",
        "src/",
    ] {
        assert_eq!(
            relative(root, path).unwrap_err().to_string(),
            "FILE_SCOPE_INVALID_PATH"
        );
    }
    assert_eq!(relative("/", "/src/lib.rs").unwrap(), "src/lib.rs");
    assert_eq!(relative("/", "/").unwrap(), ".");
}

#[test]
fn resolve_selector_accepts_canonical_host_paths_when_non_overlapping() {
    let provider = "/workspaces/darklord";
    let physical = "/srv/ai/workspaces/darklord";
    assert_eq!(
        resolve_selector(provider, physical, false, "src/lib.rs").unwrap(),
        "src/lib.rs"
    );
    assert_eq!(
        resolve_selector(provider, physical, false, "/workspaces/darklord/src/lib.rs").unwrap(),
        "src/lib.rs"
    );
    assert_eq!(
        resolve_selector(provider, physical, false, "/workspaces/darklord").unwrap(),
        "."
    );
    assert_eq!(
        resolve_selector(
            provider,
            physical,
            false,
            "/srv/ai/workspaces/darklord/src/lib.rs"
        )
        .unwrap(),
        "src/lib.rs"
    );
    assert_eq!(
        resolve_selector(provider, physical, false, "/srv/ai/workspaces/darklord").unwrap(),
        "."
    );
    assert_eq!(
        resolve_selector(
            provider,
            physical,
            true,
            "/srv/ai/workspaces/darklord/src/lib.rs"
        )
        .unwrap(),
        "src/lib.rs"
    );
    assert_eq!(
        resolve_selector(provider, physical, true, "/workspaces/darklord/src/lib.rs")
            .unwrap_err()
            .to_string(),
        "FILE_SCOPE_OUTSIDE_WORKSPACE"
    );
}

#[test]
fn resolve_selector_rejects_siblings_traversals_and_overlapping_roots() {
    let provider = "/workspaces/darklord";
    let physical = "/srv/ai/workspaces/darklord";
    for outside in [
        "/srv/ai/workspaces/darklord-other/src/lib.rs",
        "/srv/ai/workspaces/darklord-other",
        "/workspaces/darklord-other/src/lib.rs",
        "/workspaces/darklord-other",
        "/srv/ai/workspaces/other/src/lib.rs",
        "/workspaces/other/src/lib.rs",
        "/etc/passwd",
        "/",
    ] {
        assert_eq!(
            resolve_selector(provider, physical, false, outside)
                .unwrap_err()
                .to_string(),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
            "{outside}"
        );
    }
    for invalid in [
        "/srv/ai/workspaces/darklord/../other",
        "/srv/ai/workspaces/darklord/src/../secret",
        "/srv/ai/workspaces/darklord/.",
        "/srv/ai/workspaces/darklord/..",
        "/srv/ai/workspaces/darklord/./src",
        "/srv/ai/workspaces/darklord/src//lib.rs",
        "/srv/ai/workspaces/darklord/",
        "/srv/ai/workspaces/darklord/src/",
        "/workspaces/darklord/../other",
        "../secret",
    ] {
        assert_eq!(
            resolve_selector(provider, physical, false, invalid)
                .unwrap_err()
                .to_string(),
            "FILE_SCOPE_INVALID_PATH",
            "{invalid}"
        );
    }
    assert_overlap_safety();
}

fn assert_overlap_safety() {
    let provider = "/workspaces/darklord";
    for physical in ["/", "/workspaces", "/srv/ai/workspaces/darklord/"] {
        for blocked in ["/etc/passwd", "/workspaces/other/file", "/src/lib.rs", "/"] {
            assert_eq!(
                resolve_selector(provider, physical, false, blocked)
                    .unwrap_err()
                    .to_string(),
                "FILE_SCOPE_OUTSIDE_WORKSPACE",
                "physical={physical} blocked={blocked}"
            );
        }
        assert_eq!(
            resolve_selector(provider, physical, false, "/workspaces/darklord/src/lib.rs").unwrap(),
            "src/lib.rs"
        );
    }
    assert_eq!(
        resolve_selector(provider, "/", true, "/src/lib.rs").unwrap(),
        "src/lib.rs"
    );
    assert_eq!(
        resolve_selector(
            "/workspaces",
            "/workspaces/darklord",
            false,
            "/workspaces/darklord/file"
        )
        .unwrap(),
        "darklord/file"
    );
}
