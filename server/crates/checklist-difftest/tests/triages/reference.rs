use std::{fs, os::unix::fs::DirBuilderExt, path::Path, process::Command, time::Instant};

pub fn run() -> serde_json::Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let fixed = root.join(".local/swift-ws/wSRV/src");
    let scratch = fixed.join("../.build");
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
        .expect("incremental Swift build");
    assert!(built.success(), "Swift reference build failed");
    let build = start.elapsed();
    let basename = format!("checklist-3b-{}", uuid::Uuid::new_v4());
    let directory = scratch
        .join(&basename)
        .canonicalize()
        .unwrap_or_else(|_| scratch.join(&basename));
    let trash = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".Trash")
        .join(basename);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let execution = (|| {
        fs::write(directory.join("scenarios.json"), crate::EXPECTED)?;
        let start = Instant::now();
        let mut run = bounded(150);
        run.args([
            "/usr/bin/nice",
            "-n",
            "15",
            "/usr/bin/xcrun",
            "xctest",
            "-XCTest",
            "ChecklistDifferentialReferenceTests.TriageCases/test3B",
        ])
        .arg(scratch.join("debug/ChecklistDifferentialReferenceTests.xctest"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &directory)
        .env("TMPDIR", &directory)
        .env("CHECKLIST_3B_RUN", &directory)
        .current_dir(&fixed);
        if let Ok(value) = std::env::var("CHECKLIST_3B_CASE") {
            run.env("CHECKLIST_3B_CASE", value);
        }
        if !run.status()?.success() {
            return Err(std::io::Error::other("Swift XCTest failed"));
        }
        println!(
            "3B Swift incremental build {:?}; XCTest {:?}",
            build,
            start.elapsed()
        );
        fs::read(directory.join("observed.json"))
    })();
    fs::rename(&directory, &trash).expect("move owned Swift fixture to Trash");
    serde_json::from_slice(&execution.expect("observed Swift trace")).expect("valid Swift trace")
}

fn bounded(seconds: u16) -> Command {
    let mut command = Command::new("/usr/bin/perl");
    command.args([
        "-e",
        "alarm shift; exec @ARGV or die $!",
        &seconds.to_string(),
    ]);
    command
}
