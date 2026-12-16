use super::{Mode, format_version, parse_mode};
use std::ffi::OsString;

fn args(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

#[test]
fn format_version_handles_optional_commit() {
    assert_eq!(format_version("0.1.0", None), "checklist-server 0.1.0");
    assert_eq!(
        format_version("0.1.0", Some("  ")),
        "checklist-server 0.1.0"
    );
    assert_eq!(
        format_version("0.1.0", Some("6cd17b5e")),
        "checklist-server 0.1.0 (6cd17b5e)"
    );
}

#[test]
fn parse_mode_handles_seal_object_delta_and_btrfs_fd() {
    let spec = "b93c9bfa-b762-4141-a9a9-488bc8f49d27";
    assert_eq!(
        parse_mode(&args(&["--seal-object-delta", spec])).unwrap(),
        Mode::SealObjectDelta(OsString::from(spec), false)
    );
    assert_eq!(
        parse_mode(&args(&["--seal-object-delta-btrfs-fd", spec])).unwrap(),
        Mode::SealObjectDelta(OsString::from(spec), true)
    );
    assert!(parse_mode(&args(&["--seal-object-delta"])).is_err());
    assert!(parse_mode(&args(&["--seal-object-delta-btrfs-fd"])).is_err());
    assert!(parse_mode(&args(&["--seal-object-delta-btrfs-fd", spec, "extra"])).is_err());
    assert_eq!(
        parse_mode(&args(&["--private-backup-worker"])).unwrap(),
        Mode::PrivateWorker(false)
    );
    assert_eq!(
        parse_mode(&args(&["--private-backup-worker-btrfs-fd"])).unwrap(),
        Mode::PrivateWorker(true)
    );
}
