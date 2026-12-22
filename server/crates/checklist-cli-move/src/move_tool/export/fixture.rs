//! Keep synthetic SQLite and link fixtures out of the shared Cargo profile.
use std::{
    fs, io,
    ops::Deref,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub(super) struct Fixture {
    path: PathBuf,
    trash: Option<PathBuf>,
}

impl Deref for Fixture {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

pub(super) fn fixture_directory() -> io::Result<Fixture> {
    let temp = std::env::temp_dir().canonicalize()?;
    // The outer lease survives an individual test panic or killed process.
    let managed = temp
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().starts_with(b".fleet-task-v2-"))
        || std::env::var_os("CHECKLIST_GATE_RUN_DIR").is_some();
    let workspace_trash = Path::new("/workspaces/.trash");
    let (root, trash) = if managed {
        (temp, None)
    } else if workspace_trash.is_dir() && !workspace_trash.is_symlink() {
        (
            PathBuf::from("/workspaces"),
            Some(workspace_trash.to_owned()),
        )
    } else {
        let home = std::env::home_dir().ok_or_else(|| io::Error::other("no fixture home"))?;
        let trash = home.join(".Trash");
        fs::create_dir_all(&trash)?;
        (home.canonicalize()?, Some(trash))
    };
    let path = root.join(format!("checklist-export-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    Ok(Fixture { path, trash })
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let Some(trash) = &self.trash else { return };
        let dest = trash.join(self.path.file_name().unwrap());
        let Err(error) = fs::rename(&self.path, dest) else {
            return;
        };
        let message = format!("Could not retire {}: {error}", self.path.display());
        eprintln!("{message}");
        assert!(std::thread::panicking(), "{message}");
    }
}

#[test]
fn failed_export_leaves_scratch_in_the_lease_or_trash() {
    let fixture = fixture_directory().unwrap();
    let path = fixture.path.clone();
    let trash = fixture.trash.clone();
    let marker = path.join("partial");
    fs::write(&marker, "test").unwrap();
    let failure = std::panic::catch_unwind(move || {
        let _owned = fixture;
        panic!("simulated export failure");
    });
    assert!(failure.is_err());
    if let Some(trash) = trash {
        assert!(!path.exists());
        assert!(
            trash
                .join(path.file_name().unwrap())
                .join("partial")
                .is_file()
        );
    } else {
        assert!(path.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        assert!(marker.is_file());
    }
}
