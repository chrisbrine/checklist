use crate::swift_reference::{bounded, build};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::DirBuilderExt, time::Instant};

pub(crate) fn run(cases: &[(&str, &str)]) -> Value {
    let (fixed, build) = build(
        "start targeted Swift reference build",
        "targeted Swift reference build failed",
    );
    let scratch = fixed.join("../.build");
    let basename = format!("checklist-3a-{}", uuid::Uuid::new_v4());
    let directory = scratch.join(&basename);
    let trash = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".Trash")
        .join(basename);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .expect("owned test store directory");
    let execution = (|| {
        let suites:Value=json!(cases.iter().map(|(name,fixture)|json!({"name":name,"steps":serde_json::from_str::<Value>(fixture).unwrap()})).collect::<Vec<_>>());
        fs::write(
            directory.join("3A.json"),
            serde_json::to_vec(&suites).unwrap(),
        )?;
        let start = Instant::now();
        let run = bounded(150)
            .args([
                "/usr/bin/nice",
                "-n",
                "15",
                "/usr/bin/xcrun",
                "xctest",
                "-XCTest",
                "ChecklistDifferentialReferenceTests.ProjectCases/test3A",
            ])
            .arg(scratch.join("debug/ChecklistDifferentialReferenceTests.xctest"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &directory)
            .env("TMPDIR", &directory)
            .env("CHECKLIST_3A_RUN", &directory)
            .env("AppleLanguages", "(en-US)")
            .env("AppleLocale", "en_US")
            .current_dir(&fixed)
            .status()?;
        if !run.success() {
            return Err(std::io::Error::other("3A Swift XCTest failed"));
        }
        println!("3A Swift build {:?}; XCTest {:?}", build, start.elapsed());
        fs::read(directory.join("3A-result.json"))
    })();
    fs::rename(&directory, &trash).expect("move owned Swift reference test stores to Trash");
    serde_json::from_slice(&execution.expect("actual Swift trace")).expect("valid Swift trace")
}
