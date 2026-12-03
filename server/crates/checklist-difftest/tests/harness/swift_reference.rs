use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder},
    os::unix::fs::DirBuilderExt,
    path::Path,
    process::Command,
    time::Instant,
};

const TEST_TARGET: &str = "ChecklistDifferentialReferenceTests";

pub(super) fn run(checkout: &Path, fixture: &str) -> Result<(Value, Value, [i64; 2]), String> {
    let workspace = checkout.join(".local/swift-ws/wSRV/src");
    let scratch = workspace.join("../.build");
    if !workspace.join("Package.swift").is_file() {
        return Err("missing fixed Swift reference workspace".into());
    }
    let started = Instant::now();
    let build = Command::new("/usr/bin/perl")
        .args(["-e", "alarm shift; exec @ARGV or die $!", "1200"])
        .args(["/usr/bin/nice", "-n", "15", "/usr/bin/swift", "build"])
        .args(["--scratch-path", "../.build", "--target", TEST_TARGET])
        .arg("--disable-automatic-resolution")
        .current_dir(&workspace)
        .output()
        .map_err(|_| "could not start the targeted Swift build")?;
    if !build.status.success() {
        return Err(format!(
            "Swift reference target build failed ({})",
            build.status
        ));
    }
    let build_ms = started.elapsed().as_millis();
    let bundle = scratch.join(format!("debug/{TEST_TARGET}.xctest"));
    let executable = bundle.join(format!("Contents/MacOS/{TEST_TARGET}"));
    let digest = crate::script::file_digest(&executable)
        .map_err(|_| "targeted Swift build did not produce the reference XCTest bundle")?;

    let name = format!("checklist-2d-{}", uuid::Uuid::new_v4());
    let run_dir = scratch.join(&name);
    let trash = std::env::var_os("HOME")
        .map(|home| std::path::PathBuf::from(home).join(".Trash").join(&name))
        .ok_or("missing home Trash for the reference store")?;
    DirBuilder::new()
        .mode(0o700)
        .create(&run_dir)
        .map_err(|_| "could not create isolated Swift reference directory")?;
    let result = execute(&workspace, &bundle, &run_dir, fixture);
    fs::rename(run_dir, trash)
        .map_err(|_| "could not move the Swift reference directory to Trash")?;
    let (report, run_ms, window) = result?;
    Ok((
        report,
        json!({
            "binary_sha256":digest, "protocol":"2D JSON v1", "transport":"ChecklistCore in-process XCTest",
            "capabilities":["project_settings_get","project_settings_save"],
            "build_ms":build_ms, "run_ms":run_ms,
        }),
        window,
    ))
}

fn execute(
    workspace: &Path,
    bundle: &Path,
    run_dir: &Path,
    fixture: &str,
) -> Result<(Value, u128, [i64; 2]), String> {
    fs::write(run_dir.join("case.json"), fixture).map_err(|_| "could not write Swift fixture")?;
    let started = Instant::now();
    let start_time = crate::script::epoch_seconds();
    let test = Command::new("/usr/bin/perl")
        .args(["-e", "alarm shift; exec @ARGV or die $!", "45"])
        .args(["/usr/bin/nice", "-n", "15", "/usr/bin/xcrun", "xctest"])
        .arg(bundle)
        .current_dir(workspace)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", run_dir)
        .env("TMPDIR", run_dir)
        .env("CHECKLIST_DIFFERENTIAL_RUN", run_dir)
        .output()
        .map_err(|_| "could not run the Swift reference XCTest")?;
    let finish_time = crate::script::epoch_seconds();
    if !test.status.success() {
        let output = String::from_utf8_lossy(&test.stdout);
        let failures = output.lines().filter_map(|line| {
            line.split_once("OwnerSettingsTests.swift:")
                .and_then(|(_, location)| {
                    let (number, _) = location.split_once(':')?;
                    number.parse::<u32>().ok()
                })
        });
        return Err(format!(
            "Swift reference XCTest failed ({}) at test source lines {:?}",
            test.status,
            failures.collect::<Vec<_>>()
        ));
    }
    let bytes = fs::read(run_dir.join("result.json"))
        .map_err(|_| "Swift reference XCTest did not write a trace")?;
    let report = serde_json::from_slice(&bytes).map_err(|_| "invalid Swift reference JSON")?;
    Ok((
        report,
        started.elapsed().as_millis(),
        [start_time, finish_time],
    ))
}
