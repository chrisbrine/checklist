use ring::digest::{Context, SHA256, digest};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::OnceLock,
};

pub(crate) const FAMILIES: &str = include_str!("../../fixtures/7Aa/families.txt");

pub(crate) struct Fixture {
    pub root: PathBuf,
    case: String,
    fence: String,
    source_digest: String,
}

impl Fixture {
    pub(crate) fn new(case: &str) -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .expect("resolve the temporary directory for move export")
            .join(format!(
                "checklist-move-export-{case}-{}",
                uuid::Uuid::new_v4()
            ));
        let generator = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/7Aa/make_capture.py");
        let output = Command::new("python3")
            .arg(generator)
            .arg(&root)
            .arg(case)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let source_digest = file_sha(&root.join("capture/database.sqlite"));
        Self {
            root,
            case: case.into(),
            fence: String::from_utf8(output.stdout).unwrap().trim().into(),
            source_digest,
        }
    }

    fn run(&self, output: &str, digest: &str) -> Output {
        let mut command = Command::new(binary());
        self.export_args(&mut command, output, digest)
            .output()
            .unwrap()
    }

    fn export_args<'a>(
        &self,
        command: &'a mut Command,
        output: &str,
        digest: &str,
    ) -> &'a mut Command {
        command
            .args(["move", "export", "--capture"])
            .arg(self.root.join("capture"))
            .arg("--fence")
            .arg(self.root.join("fence.json"))
            .args(["--fence-sha256", digest, "--output"])
            .arg(self.root.join(output))
            .args(["--exporter-build", "7Aa-fixture-build"])
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) fn peak_rss(&self) -> (u64, Value) {
        // A fresh monitor launches only the exporter, so RUSAGE_CHILDREN
        // measures that process and excludes fixture generation and parsing.
        let mut command = Command::new("python3");
        command
            .args(["-c", "import resource, subprocess, sys\nresult = subprocess.run(sys.argv[1:])\nif result.returncode:\n    sys.exit(1)\npeak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss\nprint(peak if sys.platform == 'darwin' else peak * 1024)"])
            .arg(binary());
        let result = self
            .export_args(&mut command, "output", &self.fence)
            .output()
            .unwrap();
        let timing = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{}: {timing}", self.case);
        let peak = String::from_utf8(result.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap();
        let manifest = serde_json::from_reader(BufReader::new(
            fs::File::open(self.root.join("output/manifest.json")).unwrap(),
        ))
        .unwrap();
        eprintln!("{}: peak exporter RSS {peak} bytes", self.case);
        self.verify_source_unchanged();
        (peak, manifest)
    }

    pub(crate) fn succeeds(&self, output: &str) -> Value {
        let result = self.run(output, &self.fence);
        assert!(
            result.status.success(),
            "{}: {}",
            self.case,
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&fs::read(self.root.join(output).join("manifest.json")).unwrap())
            .unwrap()
    }

    pub(crate) fn refuses(&self, output: &str, clue: &str) {
        self.refuse_with_digest(output, &self.fence, clue);
    }

    pub(crate) fn refuse_with_digest(&self, output: &str, digest: &str, clue: &str) {
        let result = self.run(output, digest);
        assert!(!result.status.success(), "accepted {}", self.case);
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(
            error.contains(clue),
            "{}: expected {clue:?} in {error:?}",
            self.case
        );
        assert!(!self.root.join(output).join("manifest.json").exists());
        self.verify_source_unchanged();
    }

    /// The owner archive selection that names the same source as the fixture fence.
    pub(crate) fn selection(&self) -> Value {
        let fence: Value =
            serde_json::from_slice(&fs::read(self.root.join("fence.json")).unwrap()).unwrap();
        serde_json::json!({
            "format": "checklist-archive-selection", "version": 1,
            "selection_id": fence["fence_id"], "source_incarnation": fence["source_incarnation"],
            "source_manifest_sha256": fence["source_manifest_sha256"],
            "captured_at": fence["captured_at"],
        })
    }

    /// Run `checklist move archive` with `selection` written outside the capture.
    pub(crate) fn archive(&self, output: &str, selection: &Value) -> Output {
        let path = self.root.join(format!("{output}-selection.json"));
        fs::write(&path, serde_json::to_vec(selection).unwrap()).unwrap();
        self.archive_at(output, &path)
    }

    /// Run `checklist move archive` with the selection document at `path`.
    pub(crate) fn archive_at(&self, output: &str, path: &Path) -> Output {
        Command::new(binary())
            .args(["move", "archive", "--capture"])
            .arg(self.root.join("capture"))
            .arg("--selection")
            .arg(path)
            .arg("--output")
            .arg(self.root.join(output))
            .args(["--exporter-build", "7Aa-fixture-build"])
            .output()
            .unwrap()
    }

    pub(crate) fn rows(&self, output: &str, name: &str) -> Vec<Value> {
        let path = self
            .root
            .join(output)
            .join("records")
            .join(format!("{name}.ndjson"));
        fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{path:?}: {e}"))
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    pub(crate) fn inventory(&self, output: &str, descriptor: &Value) -> Vec<Value> {
        let path = self
            .root
            .join(output)
            .join(descriptor["path"].as_str().unwrap());
        BufReader::new(fs::File::open(path).unwrap())
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect()
    }

    pub(crate) fn verify_source_unchanged(&self) {
        let path = self.root.join("capture/database.sqlite");
        assert_eq!(self.source_digest, file_sha(&path));
        assert!(!self.root.join("capture/database.sqlite-shm").exists());
        assert!(!self.root.join("capture/database.sqlite-journal").exists());
    }

    pub(crate) fn verify_seal(&self, output: &str, manifest: &Value) {
        let seal = serde_json::json!({
            "source_fingerprint":manifest["source_fingerprint"],
            "source_incarnation":manifest["source_incarnation"],
            "source_fence_id":manifest["source_fence_id"],
            "files":manifest["files"], "families":manifest["families"],
            "managed_inventory":manifest["managed_inventory"],
        });
        assert_eq!(
            manifest["source_snapshot_id"],
            sha(&serde_json::to_vec(&seal).unwrap())
        );
        let files = self.inventory(output, &manifest["files"]);
        for f in files
            .iter()
            .chain([&manifest["files"], &manifest["managed_inventory"]])
        {
            let bytes = fs::read(self.root.join(output).join(f["path"].as_str().unwrap())).unwrap();
            assert_eq!(f["sha256"], sha(&bytes));
            assert_eq!(f["bytes"], bytes.len().to_string());
            if !f["path"].as_str().unwrap().starts_with("managed/") {
                assert_eq!(
                    f["record_count"],
                    bytes.iter().filter(|b| **b == b'\n').count()
                );
            }
        }
    }

    pub(crate) fn assert_no_capabilities(&self, manifest: &Value) {
        let files = self.inventory("output", &manifest["files"]);
        for f in files
            .iter()
            .chain([&manifest["files"], &manifest["managed_inventory"]])
        {
            let bytes =
                fs::read(self.root.join("output").join(f["path"].as_str().unwrap())).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("SYNTHETIC-CAPABILITY-FIXTURE"));
        }
    }
}

fn file_sha(path: &Path) -> String {
    let mut reader = BufReader::new(fs::File::open(path).unwrap());
    let mut hash = Context::new(&SHA256);
    loop {
        let chunk = reader.fill_buf().unwrap();
        if chunk.is_empty() {
            break;
        }
        hash.update(chunk);
        let count = chunk.len();
        reader.consume(count);
    }
    hash.finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn binary() -> PathBuf {
    static SIBLING: OnceLock<Result<PathBuf, String>> = OnceLock::new();

    let path = if let Some(path) = std::env::var_os("CHECKLIST_MOVE_EXPORT_BIN") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "CHECKLIST_MOVE_EXPORT_BIN is not a file: {path:?}"
        );
        path
    } else {
        match SIBLING.get_or_init(build_sibling_if_missing) {
            Ok(path) => path.clone(),
            Err(error) => panic!("{error}"),
        }
    };
    path.canonicalize().unwrap()
}

fn sibling_build_command(profile_dir: &Path, target_dir: &Path) -> Command {
    let mut cargo = checklist_quality_compiler::cargo_command(env!("CARGO"));
    cargo
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "-p",
            "checklist-cli",
            "--bin",
            "checklist",
        ])
        .arg("--target-dir")
        .arg(target_dir);
    let profile = profile_dir.file_name().unwrap();
    if profile == "debug" {
        cargo.args(checklist_difftest::DEV_FEATURES_ARGS);
    } else {
        cargo.arg("--profile").arg(profile);
    }
    cargo
}

fn build_sibling_if_missing() -> Result<PathBuf, String> {
    let profile_dir = Path::new(env!("CARGO_BIN_EXE_checklist-difftest"))
        .parent()
        .unwrap();
    let binary = profile_dir.join(format!("checklist{}", std::env::consts::EXE_SUFFIX));
    if !binary.is_file() {
        let target_dir = profile_dir.parent().unwrap();
        let mut cargo = sibling_build_command(profile_dir, target_dir);
        let output = cargo
            .output()
            .map_err(|error| format!("Could not run Cargo to build {binary:?}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "Cargo failed to build {binary:?} ({}):\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        if !binary.is_file() {
            return Err(format!("Cargo finished without producing {binary:?}"));
        }
    }
    Ok(binary)
}

#[test]
fn move_export_cargo_command_strips_package_and_manifest_env() {
    let cmd = sibling_build_command(Path::new("target/debug"), Path::new("target"));
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "CARGO_PKG_NAME" && v.is_none())
    );
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "CARGO_MANIFEST_DIR" && v.is_none())
    );
    assert!(
        cmd.get_envs()
            .all(|(k, v)| v.is_none() || !checklist_quality_compiler::is_package_cargo_env(k))
    );
    let debug_args: Vec<_> = cmd.get_args().collect();
    assert!(debug_args.windows(4).any(|w| w == checklist_difftest::DEV_FEATURES_ARGS));
    let release_cmd = sibling_build_command(Path::new("target/release"), Path::new("target"));
    let release_args: Vec<_> = release_cmd.get_args().collect();
    assert!(
        !release_args
            .iter()
            .any(|arg| *arg == checklist_difftest::DEV_FEATURES_ARGS[1] || *arg == checklist_difftest::DEV_FEATURES_ARGS[3])
    );
}
