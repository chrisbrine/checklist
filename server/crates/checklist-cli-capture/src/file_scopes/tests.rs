use super::*;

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
    assert!(relative(root, &format!("{root}/../Cargo.toml")).is_err());
    assert_eq!(relative("/", "/src/lib.rs").unwrap(), "src/lib.rs");
    assert_eq!(relative("/", "/").unwrap(), ".");
}
