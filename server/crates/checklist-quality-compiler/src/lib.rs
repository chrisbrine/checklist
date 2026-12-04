use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

pub use toolchain::Toolchain;

mod dep_info;
mod events;
pub mod flags;
mod lint_run;
mod receipt;
mod toolchain;
pub mod wrapper;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Audit<'a> {
    workspace: &'a Path,
    target_directory: &'a Path,
    members: &'a BTreeSet<String>,
    directories: BTreeSet<&'a str>,
    toolchain: &'a Toolchain,
    receipts: PathBuf,
    run: lint_run::LintRun,
    _lock: File,
}

impl<'a> Audit<'a> {
    pub fn open(
        workspace: &'a Path,
        target_directory: &'a Path,
        members: &'a BTreeSet<String>,
        directories: BTreeSet<&'a str>,
        toolchain: &'a Toolchain,
    ) -> Result<Self> {
        let receipts = target_directory.join(lint_run::DIRECTORY);
        fs::create_dir_all(receipts.join(receipt::DIRECTORY))?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(receipts.join("audit-lock"))?;
        lock.lock()?;
        Ok(Self {
            workspace,
            target_directory,
            members,
            directories,
            toolchain,
            run: lint_run::LintRun::open(&receipts)?,
            receipts,
            _lock: lock,
        })
    }

    pub fn collect(&self, target: Option<&str>, assembled: bool, strict: bool) -> Result<Vec<u8>> {
        let run = || {
            let mut command = Command::new("cargo");
            self.toolchain.configure(&mut command);
            wrapper::configure(&mut command, &self.receipts, &self.run, &self.directories)?;
            collect_clippy(command, self.workspace, target, assembled, strict)
        };
        let output = run()?;
        let missing = self.missing(&output)?;
        if missing.is_empty() {
            return Ok(output);
        }
        self.clean(target, &missing)?;
        let output = run()?;
        let missing = self.missing(&output)?;
        if !missing.is_empty() {
            return Err(format!(
                "Clippy has no matching compiler receipts after rebuilding: {missing:?}"
            )
            .into());
        }
        Ok(output)
    }

    fn missing(&self, output: &[u8]) -> Result<BTreeSet<String>> {
        dep_info::verify(output, self.workspace, self.members)?;
        receipt::missing(
            output,
            &self.receipts,
            self.run.path(),
            self.toolchain,
            self.members,
        )
    }

    fn clean(&self, target: Option<&str>, packages: &BTreeSet<String>) -> Result<()> {
        let mut command = Command::new("cargo");
        self.toolchain.configure(&mut command);
        command
            .current_dir(self.workspace)
            // Clippy uses Cargo's dev profile for both the normal and test units.
            .args(["clean", "--locked", "--offline", "--profile", "dev"])
            .arg("--target-dir")
            .arg(self.target_directory);
        if let Some(target) = target {
            command.args(["--target", target]);
        }
        for package in packages {
            command.args(["-p", package]);
        }
        let output = command.output()?;
        if !output.status.success() {
            return Err(format!(
                "cargo clean failed for {packages:?} ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(())
    }
}

fn collect_clippy(
    mut command: Command,
    workspace: &Path,
    target: Option<&str>,
    assembled: bool,
    strict: bool,
) -> Result<Vec<u8>> {
    command
        .current_dir(workspace)
        .env("CLIPPY_CONF_DIR", workspace)
        .env("SQLX_OFFLINE", "true")
        .args([
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--keep-going",
            "--message-format=json",
        ]);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    if assembled {
        command.args(["--features", "checklist-difftest/assembled-3i"]);
    }
    if strict {
        command.args(["--", "-D", "warnings"]);
    }
    let output = command.output()?;
    if !output.status.success() {
        let rendered_errors = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(render_error)
            .collect::<Vec<_>>()
            .join("");
        return Err(format!(
            "Clippy failed for {} ({}):\n{rendered_errors}{}",
            target.unwrap_or("host"),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn render_error(line: &str) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(line).ok()?;
    let message = event.get("message")?;
    if message["level"] != "error" {
        return None;
    }
    message["rendered"].as_str().map(str::to_owned)
}
