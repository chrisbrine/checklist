use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub(crate) fn build(start_failure: &str, build_failure: &str) -> (PathBuf, Duration) {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let fixed = checkout.join(".local/swift-ws/wSRV/src");
    let start = Instant::now();
    let built = bounded(960)
        .args([
            "/usr/bin/nice",
            "-n",
            "15",
            "/usr/bin/swift",
            "build",
            "--scratch-path",
            "../.build",
            "--target",
            "ChecklistDifferentialReferenceTests",
            "--disable-automatic-resolution",
        ])
        .current_dir(&fixed)
        .status()
        .expect(start_failure);
    assert!(built.success(), "{build_failure}");
    (fixed, start.elapsed())
}

pub(crate) fn bounded(seconds: u16) -> Command {
    let mut command = Command::new("/usr/bin/perl");
    command.args([
        "-e",
        "alarm shift; exec @ARGV or die $!",
        &seconds.to_string(),
    ]);
    command
}
