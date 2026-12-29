use super::*;
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Folder(PathBuf);

impl Folder {
    /// A directory on a file system that has marks: `/tmp` of a container is an overlay.
    fn new() -> Self {
        let roots = [std::env::temp_dir(), PathBuf::from("/dev/shm")];
        let found = roots.into_iter().find_map(|root| {
            let dir = root.join(format!("cl-lasting-{}", Uuid::new_v4()));
            fs::create_dir_all(dir.join("workspaces/project")).ok()?;
            fs::write(dir.join("machine-id"), "0123456789abcdef0123456789abcdef\n").ok()?;
            let folder = Self(dir);
            folder.marks("project").is_ok().then_some(folder)
        });
        found.expect("a temporary file system with lasting marks")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join("workspaces").join(name)
    }

    fn marks(&self, name: &str) -> io::Result<String> {
        let folder = File::open(self.path(name))?;
        let marks = marks(&folder, &self.0.join("machine-id"))?;
        serde_json::to_string(&marks).map_err(io::Error::other)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn marks_follow_the_folder_and_not_its_path() {
    let fixture = Folder::new();
    let first = fixture.marks("project").unwrap();
    fs::write(fixture.path("project").join("file"), "work").unwrap();
    fs::create_dir(fixture.path("project").join("nested")).unwrap();
    assert_eq!(
        fixture.marks("project").unwrap(),
        first,
        "work in the folder"
    );
    fs::rename(fixture.path("project"), fixture.path("moved")).unwrap();
    assert_eq!(fixture.marks("moved").unwrap(), first, "a rename");
    fs::create_dir(fixture.path("project")).unwrap();
    assert_ne!(
        fixture.marks("project").unwrap(),
        first,
        "a folder at the old path"
    );
}

/// Where the standard library can read the birth time, it reads the same one. The release
/// build cannot, and there `created` fails; the marks must not.
#[test]
fn the_birth_time_is_read_in_every_build() {
    let fixture = Folder::new();
    let folder = File::open(fixture.path("project")).unwrap();
    let (seconds, nanos) = born(&folder).unwrap();
    assert!(seconds > 1_700_000_000 && nanos < 1_000_000_000);
    if let Ok(created) = folder.metadata().unwrap().created() {
        let created = created.duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(
            (created.as_secs(), created.subsec_nanos()),
            (seconds.unsigned_abs(), nanos)
        );
    }
}

/// Made and removed many times, a folder can get the same inode number back.
#[test]
fn a_folder_made_again_never_has_the_marks_of_the_removed_one() {
    let fixture = Folder::new();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..200 {
        assert!(seen.insert(fixture.marks("project").unwrap()));
        fs::remove_dir_all(fixture.path("project")).unwrap();
        fs::create_dir(fixture.path("project")).unwrap();
    }
}

#[test]
fn a_folder_that_was_swapped_after_admission_is_refused() {
    let fixture = Folder::new();
    let folder = File::open(fixture.path("project")).unwrap();
    let metadata = folder.metadata().unwrap();
    let place = ("/workspaces/project", (metadata.dev(), metadata.ino()));
    let first = read(&fixture.0, place, "t3code").unwrap();
    assert_eq!(first.unwrap().service, "t3code");
    fs::rename(fixture.path("project"), fixture.path("moved")).unwrap();
    fs::create_dir(fixture.path("project")).unwrap();
    assert!(read(&fixture.0, place, "t3code").unwrap().is_none());
    fs::remove_dir(fixture.path("project")).unwrap();
    std::os::unix::fs::symlink(fixture.path("moved"), fixture.path("project")).unwrap();
    assert!(
        read(&fixture.0, place, "t3code").is_err(),
        "a symlink to the same folder"
    );
}

#[test]
fn the_machine_id_must_be_whole_and_never_leaves_the_host() {
    let fixture = Folder::new();
    let marks = fixture.marks("project").unwrap();
    assert!(!marks.contains("0123456789abcdef"), "{marks}");
    for text in ["", "0123", "zz23456789abcdef0123456789abcdef"] {
        fs::write(fixture.0.join("machine-id"), text).unwrap();
        assert!(fixture.marks("project").is_err(), "{text}");
    }
    fs::write(fixture.0.join("machine-id"), "f".repeat(32)).unwrap();
    assert_ne!(fixture.marks("project").unwrap(), marks, "another machine");
}

/// Run as root on the target host with a container's init PID, for example
/// `CL_MEASURE_INIT=<pid> CL_MEASURE_FOLDER=/workspaces/x ... --ignored --nocapture`.
#[test]
#[ignore = "reads a live container's folder; a measure, not a check"]
fn measure_a_live_folder() {
    let root = PathBuf::from(format!(
        "/proc/{}/root",
        std::env::var("CL_MEASURE_INIT").unwrap()
    ));
    for path in std::env::var("CL_MEASURE_FOLDER").unwrap().split(',') {
        let folder = File::from(contained::open_dir(&root, path).unwrap());
        let metadata = folder.metadata().unwrap();
        let identity = (metadata.dev(), metadata.ino());
        let lasting = read(&root, (path, identity), "measured").unwrap().unwrap();
        eprintln!(
            "{path} {identity:?} {}",
            serde_json::to_string(&lasting.marks).unwrap()
        );
    }
}
