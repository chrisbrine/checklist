use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::Result;

const IDENTITY: &str = "CHECKLIST_QUALITY_TOOLCHAIN_IDENTITY";

pub(crate) struct Toolchain {
    selection: Option<String>,
    rustc: PathBuf,
    pub(super) identity: String,
}

impl Toolchain {
    pub(crate) fn resolve(workspace: &Path) -> Result<Self> {
        let selection = active_toolchain(workspace)?;
        let override_rustc =
            std::env::var_os("RUSTC").or_else(|| std::env::var_os("CARGO_BUILD_RUSTC"));
        let rustc = match (override_rustc, &selection) {
            (Some(rustc), _) => executable_path(workspace, &rustc)?,
            (None, Some(selection)) => rustup_compiler(workspace, selection)?,
            (None, None) => executable_path(workspace, OsStr::new("rustc"))?,
        };
        let mut compiler = Command::new(&rustc);
        compiler.current_dir(workspace);
        if let Some(selection) = &selection {
            compiler.env("RUSTUP_TOOLCHAIN", selection);
        }
        let identity = identify(compiler)?;
        Ok(Self {
            selection,
            rustc,
            identity,
        })
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        self.pin(command);
        command
            .env("RUSTC", &self.rustc)
            .env(IDENTITY, &self.identity);
    }

    pub(super) fn compiler(&self) -> Command {
        let mut compiler = Command::new(&self.rustc);
        self.pin(&mut compiler);
        compiler
    }

    fn pin(&self, command: &mut Command) {
        if let Some(selection) = &self.selection {
            command.env("RUSTUP_TOOLCHAIN", selection);
        }
    }
}

pub(super) fn wrapper_identity(rustc: &OsStr) -> Result<String> {
    std::env::var(IDENTITY).map_or_else(|_| identify(Command::new(rustc)), Ok)
}

fn identify(mut compiler: Command) -> Result<String> {
    let output = text("rustc -vV", compiler.arg("-vV").output()?)?;
    ["release:", "commit-hash:", "host:"]
        .map(|field| {
            output
                .lines()
                .find_map(|line| line.strip_prefix(field))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("rustc -vV did not identify {field}"))
        })
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()
        .map(|fields| fields.join(" "))
        .map_err(Into::into)
}

fn active_toolchain(workspace: &Path) -> Result<Option<String>> {
    let result = Command::new("rustup")
        .args(["show", "active-toolchain"])
        .current_dir(workspace)
        .output();
    let output = match result {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let output = text("rustup show active-toolchain", output)?;
    Ok(Some(
        output
            .split_whitespace()
            .next()
            .ok_or("missing active Rust toolchain")?
            .into(),
    ))
}

fn rustup_compiler(workspace: &Path, selection: &str) -> Result<PathBuf> {
    let output = Command::new("rustup")
        .args(["which", "--toolchain", selection, "rustc"])
        .current_dir(workspace)
        .output()?;
    Ok(PathBuf::from(text("rustup which rustc", output)?.trim()))
}

fn text(label: &str, output: Output) -> Result<String> {
    if !output.status.success() {
        return Err(format!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn executable_path(workspace: &Path, executable: &OsStr) -> Result<PathBuf> {
    let path = Path::new(executable);
    if path.components().count() > 1 {
        return Ok(workspace.join(path));
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&search)
        .map(|directory| workspace.join(directory).join(path))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| format!("cannot locate compiler {executable:?} on PATH").into())
}
