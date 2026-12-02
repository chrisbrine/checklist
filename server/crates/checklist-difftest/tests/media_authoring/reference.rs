use serde_json::Value;
use std::{fs, os::unix::fs::DirBuilderExt, path::Path, process::Command, time::Instant};

pub fn run(fixture: &str) -> Value {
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
        .expect("start fixed Swift reference build");
    assert!(built.success(), "Swift reference build");
    let build = start.elapsed();

    let name = format!("checklist-3ga-{}", uuid::Uuid::new_v4());
    let scratch = fixed.join("../.build");
    let directory = scratch.join(&name);
    let trash = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".Trash")
        .join(name);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .expect("owned reference directory");
    let execution = (|| {
        fs::write(directory.join("3Ga.json"), fixture)?;
        let start = Instant::now();
        let result = bounded(150)
            .args([
                "/usr/bin/nice",
                "-n",
                "15",
                "/usr/bin/xcrun",
                "xctest",
                "-XCTest",
                "ChecklistDifferentialReferenceTests.MediaAuthoringCases/test3Ga",
            ])
            .arg(scratch.join("debug/ChecklistDifferentialReferenceTests.xctest"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &directory)
            .env("TMPDIR", &directory)
            .env("CHECKLIST_3GA_RUN", &directory)
            .env("AppleLanguages", "(en-US)")
            .env("AppleLocale", "en_US")
            .current_dir(&fixed)
            .status()?;
        if !result.success() {
            return Err(std::io::Error::other("3Ga Swift reference failed"));
        }
        println!("3Ga Swift build {:?}; XCTest {:?}", build, start.elapsed());
        fs::read(directory.join("3Ga-result.json"))
    })();
    fs::rename(directory, trash).expect("move the owned Swift reference store to Trash");
    serde_json::from_slice(&execution.expect("actual Swift trace")).expect("reference JSON")
}

fn bounded(seconds: u16) -> Command {
    let mut c = Command::new("/usr/bin/perl");
    c.args([
        "-e",
        "alarm shift; exec @ARGV or die $!",
        &seconds.to_string(),
    ]);
    c
}
