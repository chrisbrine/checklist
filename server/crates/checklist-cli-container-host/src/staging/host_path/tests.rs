//! Linux tests of the host path: mount choice, symlinks and the double identity check.
//! They need no privilege; temporary directories stand in for the bind mount source.

use super::*;
use crate::staging::helper::code;
use std::{fs, path::PathBuf};

struct Fixture(PathBuf);

impl Fixture {
    /// `<tmp>/source/game` is the workspace; `/workspaces` maps to `<tmp>/source`.
    fn new() -> Self {
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        let root = parent.join(format!("cl-host-path-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("source/game")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        Self(root)
    }

    fn path(&self, relative: &str) -> String {
        self.0.join(relative).to_str().unwrap().to_owned()
    }

    fn open(&self, relative: &str) -> OwnedFd {
        File::open(self.0.join(relative)).unwrap().into()
    }

    fn identity(&self, relative: &str) -> (u64, u64) {
        let seen = fs::metadata(self.0.join(relative)).unwrap();
        (seen.dev(), seen.ino())
    }

    fn bind_mount(&self, source: &str) -> Mount {
        Mount {
            kind: "bind".into(),
            source: self.path(source),
            destination: "/workspaces".into(),
        }
    }

    fn locate(&self, source: &str, workspace: &str, contained: &str) -> io::Result<String> {
        let mounts = [self.bind_mount(source)];
        let identity = self.identity("source/game");
        locate(&mounts, workspace, &self.open(contained), identity).map(|(path, _)| path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_host_path_has_the_admitted_identity_from_both_sides() {
    let fixture = Fixture::new();
    let found = fixture.locate("source", "/workspaces/game", "source/game");
    assert_eq!(found.unwrap(), fixture.path("source/game"));
    // Another directory through the container root, or another admitted identity.
    let other = fixture.locate("source", "/workspaces/game", "other");
    assert_eq!(code(&other.unwrap_err()), "ROOT_MISMATCH");
    let mounts = [fixture.bind_mount("source")];
    let contained = fixture.open("source/game");
    let wrong = locate(
        &mounts,
        "/workspaces/game",
        &contained,
        fixture.identity("other"),
    );
    assert_eq!(code(&wrong.unwrap_err()), "ROOT_MISMATCH");
}

#[test]
fn a_symlink_in_the_host_path_is_refused() {
    let fixture = Fixture::new();
    std::os::unix::fs::symlink(fixture.path("source"), fixture.path("linked")).unwrap();
    let source_link = fixture.locate("linked", "/workspaces/game", "source/game");
    assert_eq!(code(&source_link.unwrap_err()), "ROOT_MISMATCH");
    std::os::unix::fs::symlink(fixture.path("source/game"), fixture.path("source/alias")).unwrap();
    let rest_link = fixture.locate("source", "/workspaces/alias", "source/game");
    assert_eq!(code(&rest_link.unwrap_err()), "ROOT_MISMATCH");
}
