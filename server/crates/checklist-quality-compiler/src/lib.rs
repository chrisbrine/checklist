use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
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

const PACKAGE_CARGO_ENVS: &[&str] = &[
    "CARGO_BIN_NAME",
    "CARGO_CRATE_NAME",
    "CARGO_MAKEFLAGS",
    "CARGO_MANIFEST_DIR",
    "CARGO_MANIFEST_LINKS",
    "CARGO_MANIFEST_PATH",
    "CARGO_PKG_AUTHORS",
    "CARGO_PKG_DESCRIPTION",
    "CARGO_PKG_HOMEPAGE",
    "CARGO_PKG_LICENSE",
    "CARGO_PKG_LICENSE_FILE",
    "CARGO_PKG_NAME",
    "CARGO_PKG_README",
    "CARGO_PKG_REPOSITORY",
    "CARGO_PKG_RUST_VERSION",
    "CARGO_PKG_VERSION",
    "CARGO_PKG_VERSION_MAJOR",
    "CARGO_PKG_VERSION_MINOR",
    "CARGO_PKG_VERSION_PATCH",
    "CARGO_PKG_VERSION_PRE",
    "CARGO_PRIMARY_PACKAGE",
    "CARGO_TARGET_TMPDIR",
    "OUT_DIR",
];

const PACKAGE_CARGO_ENV_PREFIXES: &[&str] = &[
    "CARGO_BIN_EXE_",
    "CARGO_CDYLIB_FILE_",
    "CARGO_CFG_",
    "CARGO_DEP_",
    "CARGO_FEATURE_",
    "CARGO_MANIFEST_",
    "CARGO_PKG_",
    "CARGO_STATICLIB_FILE_",
];

/// Build a Cargo child `Command` stripped of package-scoped variables that
/// `cargo run` / `cargo test` export, so nested Cargo invocations do not
/// invalidate `rerun-if-env-changed` build scripts such as `ring`.
pub fn cargo_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    strip_package_cargo_env(&mut command);
    command
}

pub(crate) fn strip_package_cargo_env(command: &mut Command) {
    for &name in PACKAGE_CARGO_ENVS {
        command.env_remove(name);
    }
    let inherited: Vec<OsString> = std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| is_package_cargo_env(key))
        .collect();
    let configured: Vec<OsString> = command
        .get_envs()
        .filter(|(key, value)| value.is_some() && is_package_cargo_env(key))
        .map(|(key, _)| key.to_os_string())
        .collect();
    for key in inherited.into_iter().chain(configured) {
        command.env_remove(key);
    }
}

pub fn is_package_cargo_env(key: &OsStr) -> bool {
    key.to_str().is_some_and(|name| {
        PACKAGE_CARGO_ENVS.contains(&name)
            || PACKAGE_CARGO_ENV_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
    })
}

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
            let mut command = cargo_command("cargo");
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
        let mut command = cargo_command("cargo");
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
    let features = if assembled {
        "checklist-dev-features/difftest-fixture,checklist-difftest/assembled-3i"
    } else {
        "checklist-dev-features/difftest-fixture"
    };
    command.args(["--features", features]);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn cargo_command_strips_package_vars_and_keeps_global_config() {
        assert!(
            std::env::var_os("CARGO_PKG_NAME").is_some()
                && std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
            "test must run under Cargo with package variables set"
        );
        let mut command = cargo_command("cargo");
        command
            .env("CARGO_HOME", "/tmp/kept-cargo-home")
            .env("CARGO_TARGET_DIR", "/tmp/kept-target")
            .env("CARGO_BUILD_JOBS", "4")
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_PKG_CUSTOM_TEST", "leak")
            .env("CARGO_MANIFEST_CUSTOM_TEST", "leak");
        strip_package_cargo_env(&mut command);

        let envs: BTreeMap<_, _> = command.get_envs().collect();
        for key in [
            "CARGO_PKG_NAME",
            "CARGO_PKG_VERSION",
            "CARGO_PKG_VERSION_MAJOR",
            "CARGO_PKG_VERSION_MINOR",
            "CARGO_PKG_VERSION_PATCH",
            "CARGO_PKG_VERSION_PRE",
            "CARGO_PKG_CUSTOM_TEST",
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_MANIFEST_LINKS",
            "CARGO_MANIFEST_CUSTOM_TEST",
            "CARGO_PRIMARY_PACKAGE",
            "CARGO_CRATE_NAME",
            "CARGO_BIN_NAME",
            "CARGO_TARGET_TMPDIR",
            "OUT_DIR",
        ] {
            assert_eq!(envs.get(OsStr::new(key)), Some(&None), "{key} not removed");
        }
        assert_eq!(
            envs.get(OsStr::new("CARGO_HOME")),
            Some(&Some(OsStr::new("/tmp/kept-cargo-home")))
        );
        assert_eq!(
            envs.get(OsStr::new("CARGO_TARGET_DIR")),
            Some(&Some(OsStr::new("/tmp/kept-target")))
        );
        assert_eq!(
            envs.get(OsStr::new("CARGO_BUILD_JOBS")),
            Some(&Some(OsStr::new("4")))
        );
        assert_eq!(
            envs.get(OsStr::new("CARGO_NET_OFFLINE")),
            Some(&Some(OsStr::new("true")))
        );
    }

    #[cfg(unix)]
    #[test]
    fn spawned_child_inherits_no_package_or_manifest_vars() {
        let output = cargo_command("/usr/bin/env").output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let leaked: Vec<_> = stdout
            .lines()
            .filter_map(|line| line.split_once('=').map(|(key, _)| key))
            .filter(|key| is_package_cargo_env(OsStr::new(key)))
            .collect();
        assert!(
            leaked.is_empty(),
            "child inherited package vars: {leaked:?}"
        );
    }
}
