use super::*;
use std::os::unix::fs::symlink;

/// A test machine directory with a source CLI outside it. Each fixture binary is
/// a universal header followed by a `signed:<time>` marker that `fake` reads.
struct Fixture {
    root: PathBuf,
    updater: Updater,
}

impl Fixture {
    fn new(installed: &[u8]) -> Self {
        let root = std::env::temp_dir().join(format!("cli-update-{}", uuid::Uuid::new_v4()));
        let directory = root.join("machine");
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(directory.join("checklist"), installed).unwrap();
        // The updater installed this binary, so the installer pin does not apply.
        let digest = encode_hex(&digest_file(&directory.join("checklist")).unwrap());
        let record = serde_json::json!({ "sha256": digest }).to_string();
        fs::write(directory.join(RECORD), record).unwrap();
        // SAFETY: getuid has no preconditions.
        let owner = unsafe { libc::getuid() };
        let seams = Seams {
            verify: fake,
            start: fake_start,
            exec: failed_exec,
        };
        let updater = Updater::new(root.join("app-cli"), directory, owner, seams);
        Self { root, updater }
    }

    fn source(&self, data: &[u8]) {
        let path = self.root.join("app-cli");
        let _ = fs::remove_file(&path);
        fs::write(path, data).unwrap();
    }

    fn file(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.updater.path(name)).ok()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn binary(slices: &[u32], marker: &str) -> Vec<u8> {
    let mut data = 0xcafe_babe_u32.to_be_bytes().to_vec();
    data.extend((slices.len() as u32).to_be_bytes());
    for slice in slices {
        data.extend(slice.to_be_bytes());
        data.extend([0_u8; 16]);
    }
    data.extend(marker.as_bytes());
    data
}

fn signed(time: u32) -> Vec<u8> {
    binary(&[X86_64, ARM64], &format!("signed:{time}"))
}

fn fake(path: &Path) -> Option<f64> {
    let data = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&data);
    text.rsplit_once("signed:")?.1.parse().ok()
}

fn fake_start(path: &Path) -> io::Result<()> {
    let data = fs::read(path)?;
    if String::from_utf8_lossy(&data).contains("broken") {
        return Err(io::Error::other("exit status: 101"));
    }
    Ok(())
}

fn failed_exec(_: &Path) -> io::Error {
    io::Error::from_raw_os_error(libc::ENOEXEC)
}

fn refused(outcome: Outcome) -> String {
    match outcome {
        Outcome::Refused(reason) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn self_update_version_must_be_strictly_newer() {
    assert!(newer(2.0, 1.0).is_ok());
    for (candidate, installed) in [
        (1.0, 1.0),
        (1.0, 2.0),
        (f64::NAN, 1.0),
        (2.0, f64::INFINITY),
    ] {
        assert!(newer(candidate, installed).is_err());
    }
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(10));
    assert!(refused(fixture.updater.check(true)).contains("not newer"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    assert_eq!(fixture.file(STAGED), None);
}

#[test]
fn self_update_swaps_the_newer_copy_and_keeps_the_previous_binary() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
    assert_eq!(fixture.file("checklist"), Some(signed(30)));
    assert_eq!(fixture.file(PREVIOUS), Some(signed(20)));
    assert_eq!(fixture.file(STAGED), None);
    let record: serde_json::Value = serde_json::from_slice(&fixture.file(RECORD).unwrap()).unwrap();
    assert_eq!(
        record["sha256"],
        encode_hex(&digest_file(&fixture.updater.target()).unwrap())
    );
    assert_eq!(record["signed_at"], 30.0);
    let mode = fs::metadata(fixture.updater.target()).unwrap().mode();
    assert_eq!(mode & 0o777, 0o755);
    // The same source is not read again until its identity changes.
    assert_eq!(fixture.updater.check(true), Outcome::Current);
}

#[test]
fn self_update_refuses_unsigned_and_wrong_signer_copies() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&binary(&[X86_64, ARM64], "unsigned"));
    assert!(refused(fixture.updater.check(true)).contains("Developer ID"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    // The real check refuses an unsigned file and an Apple binary of another identity.
    let unsigned = fixture.root.join("app-cli");
    assert_eq!(signature::signed_cli(&unsigned), None);
    assert_eq!(signature::signed_cli(Path::new("/bin/ls")), None);
}

#[test]
fn self_update_refuses_a_symlinked_source() {
    let mut fixture = Fixture::new(&signed(20));
    let real = fixture.root.join("real-cli");
    fs::write(&real, signed(30)).unwrap();
    symlink(&real, fixture.root.join("app-cli")).unwrap();
    assert!(refused(fixture.updater.check(true)).contains("symbolic link"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
}

#[test]
fn self_update_refuses_a_source_that_changes_during_the_copy() {
    let fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    let source = open_source(&fixture.root.join("app-cli")).unwrap();
    let mut first = SourceId::of(&source.metadata().unwrap());
    first.modified.1 += 1;
    let error = fixture.updater.stage(source, first).unwrap_err();
    assert!(error.to_string().contains("changed during the copy"));
    let last = first;
    assert!(unchanged(last, last, last.size + 1).is_err());
}

#[test]
fn self_update_refuses_a_copy_without_both_slices() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&binary(&[ARM64], "signed:30"));
    assert!(refused(fixture.updater.check(true)).contains("universal"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
}

#[test]
fn self_update_defers_while_workloads_are_live() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    let source = SourceId::at(&fixture.root.join("app-cli")).unwrap();
    assert_eq!(fixture.updater.check(false), Outcome::Deferred);
    assert_eq!(fixture.updater.deferred, Some((source, 1)));
    assert_eq!(fixture.updater.check(false), Outcome::Deferred);
    assert_eq!(fixture.updater.deferred, Some((source, 2)));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    assert_eq!(fixture.file(STAGED), None);
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
    assert_eq!(fixture.updater.deferred, None);
}

#[test]
fn self_update_runs_after_six_deferred_checks_of_one_source() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    for _ in 0..DEFERRAL_LIMIT {
        assert_eq!(fixture.updater.check(false), Outcome::Deferred);
    }
    // 30 minutes after the first deferral the update runs with workloads live.
    assert_eq!(fixture.updater.check(false), Outcome::Installed);
    // A new source starts a new count.
    fixture.source(&signed(40));
    assert_eq!(fixture.updater.check(false), Outcome::Deferred);
}

#[test]
fn self_update_installs_when_the_record_write_fails() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    // A directory at the staged record path makes the record write fail.
    fs::create_dir(fixture.updater.path(&format!("{RECORD}.staged"))).unwrap();
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
    assert_eq!(fixture.file("checklist"), Some(signed(30)));
    assert_eq!(fixture.file(PREVIOUS), Some(signed(20)));
}

#[test]
fn self_update_restores_the_previous_binary_when_exec_fails() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
    fixture.updater.restart();
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    assert_eq!(fixture.file(PREVIOUS), Some(signed(20)));
    assert_eq!(fixture.file(PREVIOUS_LINK), None);
    // The next supervisor start does not try the failed CLI again.
    fixture.updater.seen = None;
    assert!(refused(fixture.updater.check(true)).contains("failed to start"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    // A build signed after the failed one is installed.
    fixture.source(&signed(40));
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
    assert_eq!(fixture.file("checklist"), Some(signed(40)));
}

#[test]
fn self_update_refuses_a_copy_that_fails_its_start_check() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&binary(&[X86_64, ARM64], "broken signed:30"));
    assert!(refused(fixture.updater.check(true)).contains("start check"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    assert_eq!(fixture.file(STAGED), None);
}

#[test]
fn self_update_refuses_a_hard_linked_or_root_owned_source() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(30));
    fs::hard_link(fixture.root.join("app-cli"), fixture.root.join("other")).unwrap();
    assert!(refused(fixture.updater.check(true)).contains("hard link"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    let error = open_source(Path::new("/bin/ls")).unwrap_err();
    assert!(error.to_string().contains("root owner"));
}

#[test]
fn self_update_keeps_an_installer_rollback_until_a_later_build() {
    let mut fixture = Fixture::new(&signed(20));
    fs::remove_file(fixture.updater.path(RECORD)).unwrap();
    // Signed times count seconds from 2001, so 30 is before the installation.
    fixture.source(&signed(30));
    assert!(refused(fixture.updater.check(true)).contains("installer placed"));
    assert_eq!(fixture.file("checklist"), Some(signed(20)));
    // A build signed after the installation (2064) replaces it.
    fixture.source(&signed(2_000_000_000));
    assert_eq!(fixture.updater.check(true), Outcome::Installed);
}

#[test]
fn self_update_skips_a_source_equal_to_the_installed_binary() {
    let mut fixture = Fixture::new(&signed(20));
    fixture.source(&signed(20));
    assert_eq!(fixture.updater.check(true), Outcome::Current);
    assert_eq!(fixture.file(PREVIOUS), None);
    assert_eq!(fixture.file(STAGED), None);
}

#[test]
fn self_update_real_check_accepts_a_copy_of_the_signed_app_cli() {
    let source = Path::new(APP_CLI_PATH);
    if !source.is_file() {
        return;
    }
    let fixture = Fixture::new(b"");
    let copy = fixture.root.join("copy");
    fs::copy(source, &copy).unwrap();
    assert!(universal(&copy).unwrap());
    let signed_at = signature::signed_cli(&copy).expect("the app CLI copy meets the requirement");
    // Seconds since 2001: the signer's clock is after 1 January 2026.
    assert!(signed_at > 788_918_400.0);
    process::start_check(&copy).expect("the app CLI copy prints its version");
}

#[test]
fn self_update_real_start_check_requires_a_version_line_and_success() {
    assert!(process::start_check(Path::new("/usr/bin/false")).is_err());
    assert!(process::start_check(Path::new("/usr/bin/true")).is_err());
}
