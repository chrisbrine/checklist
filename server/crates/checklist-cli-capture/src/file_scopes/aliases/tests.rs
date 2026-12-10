use super::super::*;
use std::{fs, os::unix::fs::symlink, time::Duration};

#[test]
fn file_scope_resolves_contained_absolute_provider_aliases() {
    let fixture = AliasFixture::new();
    let root = fixture.path.join("root");
    fs::create_dir_all(root.join("actual")).unwrap();
    fs::write(root.join("actual/note"), "fixture").unwrap();
    let provider_path = "/workspaces/provider-root";
    symlink(format!("{provider_path}/actual"), root.join("alias")).unwrap();
    symlink("../alias/note", root.join("actual/linked")).unwrap();
    symlink("/workspaces/elsewhere", root.join("external")).unwrap();
    symlink(format!("{provider_path}/missing"), root.join("dangling")).unwrap();
    let host = File::open(&root).unwrap();
    let provider = host.try_clone().unwrap().into();
    let mounts = Path::new("/proc/self/mountinfo");
    let context = Resolution {
        roots: Roots {
            host: &host,
            provider: &provider,
            host_path: path_text(&root).unwrap(),
            provider_path,
            provider_mountinfo: mounts,
        },
        host_mounts: MountLayout::read(mounts).unwrap(),
        provider_mounts: MountLayout::read(mounts).unwrap(),
        physical_root: PathBuf::from("/physical/root"),
        storage: "fixture".into(),
        deadline: Instant::now() + Duration::from_secs(5),
    };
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

struct AliasFixture {
    path: PathBuf,
    trash: PathBuf,
}

impl AliasFixture {
    fn new() -> Self {
        let (parent, trash) = if let Some(scratch) = std::env::var_os("CHECKLIST_6D_SCRATCH") {
            let parent = fs::canonicalize(scratch).unwrap();
            let trash = parent.join("trash");
            (parent, trash)
        } else {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            (home.clone(), home.join(".Trash"))
        };
        let path = parent.join(format!("checklist-file-scope-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::create_dir_all(&trash).unwrap();
        Self { path, trash }
    }
}

impl Drop for AliasFixture {
    fn drop(&mut self) {
        let name = self.path.file_name().unwrap();
        fs::rename(&self.path, self.trash.join(name)).expect("move owned scope fixture to Trash");
    }
}
