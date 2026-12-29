use super::*;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use uuid::Uuid;

struct Workspace {
    base: PathBuf,
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("checklist-asset-{}", Uuid::new_v4()));
        let root = base.join("workspace");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("images")).unwrap();
        fs::write(root.join("notes.txt"), b"release notes").unwrap();
        fs::write(root.join("images/icon.png"), b"icon fixture").unwrap();
        fs::write(base.join("outside.txt"), b"outside scope").unwrap();
        Self { base, root }
    }

    fn binding(&self) -> BrokerBinding {
        let pin = identity(&open_root(&self.root).unwrap()).unwrap();
        let material = (
            "checklist-cli-workspace-v1",
            "fixture-root",
            pin.0.to_string(),
            pin.1.to_string(),
        );
        BrokerBinding {
            provider: "codex".into(),
            native_installation: "fixture-installation".into(),
            conversation: "fixture-conversation".into(),
            subagent: None,
            parent_session: None,
            workspace_id: "fixture-workspace".into(),
            root_ref: "fixture-root".into(),
            root_fingerprint: Digest::hash(&serde_jcs::to_vec(&material).unwrap()),
            binding_scope: if cfg!(target_os = "macos") {
                "codex_desktop"
            } else {
                "codex_cli"
            }
            .into(),
            roles: ["worker".into()].into(),
            capabilities: ["attachment_add".into(), "project_icon_import".into()].into(),
        }
    }

    fn bind(&self) -> BoundWorkspace {
        BoundWorkspace::from_observed_root(&self.root, &self.binding()).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.base).unwrap();
    }
}

fn stage(root: &BoundWorkspace, path: &str, limit: u64) -> io::Result<(File, u64, String)> {
    root.stage_file(path, limit, || Ok(()), || Ok(()))
}

#[test]
fn workspace_file_stages_attachment_and_icon_selectors() {
    use std::io::Read;
    let fixture = Workspace::new();
    let root = fixture.bind();
    let icon_path = fixture.root.join("images/icon.png");
    for (selector, expected) in [
        ("notes.txt", b"release notes".as_slice()),
        (icon_path.to_str().unwrap(), b"icon fixture".as_slice()),
    ] {
        let (mut staged, size, checksum) = stage(&root, selector, expected.len() as u64).unwrap();
        let mut observed = Vec::new();
        staged.read_to_end(&mut observed).unwrap();
        assert_eq!(size, expected.len() as u64);
        assert_eq!(observed, expected);
        assert_eq!(checksum, Digest::hash(expected).to_string());
    }
}

#[test]
fn workspace_file_refuses_aliases_nonregular_outside_and_oversize() {
    let fixture = Workspace::new();
    let root = fixture.bind();
    let outside = fixture.base.join("outside.txt");
    #[cfg(unix)]
    {
        symlink(&outside, fixture.root.join("leaf-link")).unwrap();
        symlink(&fixture.base, fixture.root.join("dir-link")).unwrap();
    }
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(fixture.root.join("dir-link"))
            .arg(&fixture.base)
            .status()
            .unwrap();
        assert!(st.success());
    }
    fs::hard_link(&outside, fixture.root.join("hard-link")).unwrap();
    #[cfg(unix)]
    let selectors = [
        outside.to_str().unwrap(),
        "../outside.txt",
        "leaf-link",
        "dir-link/outside.txt",
        "hard-link",
        "images",
    ];
    #[cfg(windows)]
    let selectors = [
        outside.to_str().unwrap(),
        "../outside.txt",
        "dir-link/outside.txt",
        "hard-link",
        "images",
    ];
    for selector in selectors {
        assert!(stage(&root, selector, 256).is_err(), "{selector}");
    }
    #[cfg(windows)]
    let _ = fs::remove_dir(fixture.root.join("dir-link"));
    assert_eq!(
        stage(&root, "notes.txt", 2).unwrap_err().to_string(),
        "FILE_TOO_LARGE"
    );
}

#[test]
fn workspace_file_rechecks_root_access_and_source_before_returning() {
    let fixture = Workspace::new();
    let root = fixture.bind();
    let mut binding = fixture.binding();
    binding.root_fingerprint = Digest::hash(b"another workspace");
    assert!(BoundWorkspace::from_observed_root(&fixture.root, &binding).is_err());
    assert!(
        root.stage_file(
            "notes.txt",
            256,
            || Err(refused("FILE_ACCESS_REQUIRED")),
            || Ok(())
        )
        .is_err()
    );

    let checks = std::cell::Cell::new(0);
    let result = root.stage_file(
        "notes.txt",
        256,
        || Ok(()),
        || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                fs::write(fixture.root.join("notes.txt"), b"contents changed").unwrap();
            }
            Ok(())
        },
    );
    assert_eq!(result.unwrap_err().to_string(), "SOURCE_CHANGED");

    fs::rename(&fixture.root, fixture.base.join("old-root")).unwrap();
    fs::create_dir(&fixture.root).unwrap();
    fs::write(fixture.root.join("notes.txt"), b"substituted root").unwrap();
    assert_eq!(
        stage(&root, "notes.txt", 256).unwrap_err().to_string(),
        "ROOT_MISMATCH"
    );
}

#[cfg(unix)]
#[test]
fn workspace_file_respects_search_only_directory_access() {
    let fixture = Workspace::new();
    let root = fixture.bind();
    let images = fixture.root.join("images");
    let directories = [&fixture.base, &fixture.root, &images];
    for directory in directories {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o111)).unwrap();
    }
    let staged = stage(&root, "images/icon.png", 256);
    for directory in directories {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(staged.unwrap().1, b"icon fixture".len() as u64);
}

#[test]
fn mac_local_grants_require_the_exact_provider_and_directory_identity() {
    let fixture = Workspace::new();
    for provider in ["claude", "codex", "gemini"] {
        let mut binding = fixture.binding();
        binding.provider = provider.into();
        binding.binding_scope = format!("{provider}_mac");
        let result = BoundWorkspace::from_observed_root(&fixture.root, &binding);
        assert_eq!(result.is_ok(), cfg!(target_os = "macos"));
        assert!(BoundWorkspace::from_observed_root(&fixture.base, &binding).is_err());
        binding.provider = "different".into();
        assert!(BoundWorkspace::from_observed_root(&fixture.root, &binding).is_err());

        let mut win_binding = fixture.binding();
        win_binding.provider = provider.into();
        win_binding.binding_scope = format!("{provider}_windows");
        let win_result = BoundWorkspace::from_observed_root(&fixture.root, &win_binding);
        assert_eq!(win_result.is_ok(), cfg!(target_os = "windows"));
        assert!(BoundWorkspace::from_observed_root(&fixture.base, &win_binding).is_err());
    }
}
