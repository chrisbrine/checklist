use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{flags, lint_run, receipt::Receipt, toolchain::wrapper_identity};
use crate::Result;

const MODE: &str = "CHECKLIST_QUALITY_COMPILER_WRAPPER";
const RECEIPTS: &str = "CHECKLIST_QUALITY_RECEIPTS";
const LINTS: &str = "CHECKLIST_QUALITY_RUN_LINTS";
const PACKAGES: &str = "CHECKLIST_QUALITY_PACKAGE_DIRECTORIES";
const CHAINED: &str = "CHECKLIST_QUALITY_CHAINED_WRAPPER";

pub(super) fn configure(
    command: &mut Command,
    receipts: &Path,
    run: &lint_run::LintRun,
    directories: &BTreeSet<&str>,
) -> Result<()> {
    command
        .env(MODE, "1")
        .env(RECEIPTS, receipts)
        .env(LINTS, run.path())
        .env(PACKAGES, serde_json::to_string(directories)?)
        .env_remove("CARGO_MANIFEST_DIR")
        .env_remove("CARGO_PRIMARY_PACKAGE")
        .env("RUSTC_WRAPPER", &run.wrapper);
    match std::env::var_os("RUSTC_WRAPPER").filter(|value| !value.is_empty()) {
        Some(wrapper) => command.env(CHAINED, wrapper),
        None => command.env_remove(CHAINED),
    };
    Ok(())
}

pub(crate) fn active() -> bool {
    std::env::var_os(MODE).is_some_and(|value| value == "1")
}

pub(crate) fn run(args: impl IntoIterator<Item = OsString>) -> Result<bool> {
    let mut args = args.into_iter();
    let compiler = args.next().ok_or("missing rustc wrapper command")?;
    let args: Vec<_> = args.collect();
    let mut command = compile_command(&compiler);
    command.args(&args);
    if !audits_invocation()? {
        return Ok(command.status()?.success());
    }
    let directory = std::env::var_os(RECEIPTS).ok_or("missing compiler receipt directory")?;
    let table = std::env::var_os(LINTS).ok_or("missing current run lint table")?;
    // Cargo nests the Clippy workspace wrapper inside this compiler wrapper.
    let clippy = Path::new(&compiler).file_stem() == Some(OsStr::new("clippy-driver"));
    let rustc = if clippy {
        args.first()
            .ok_or("missing rustc command for Clippy driver")?
    } else {
        &compiler
    };
    let directory = Path::new(&directory);
    let identity = wrapper_identity(rustc)?;
    let edition = edition(&args)?;
    let lints = lint_run::forced_lints(
        Path::new(&table),
        || Command::new(rustc),
        &identity,
        edition,
    )?;
    let invocation = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let receipt = Receipt::compiled(&args, &identity, edition, &lints, invocation.clone())?;
    if receipt.is_some() && !clippy {
        return Err("workspace member compilation did not use Clippy".into());
    }
    let success = run_compiler(command, &lints, &invocation)?;
    if let (true, Some(receipt)) = (success, receipt) {
        receipt.publish(directory)?;
    }
    Ok(success)
}

fn audits_invocation() -> Result<bool> {
    let Some(directory) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        return Ok(false);
    };
    let packages: BTreeSet<PathBuf> = serde_json::from_str(&std::env::var(PACKAGES)?)?;
    Ok(packages.contains(Path::new(&directory)))
}

fn compile_command(compiler: &OsStr) -> Command {
    let mut command = match std::env::var_os(CHAINED) {
        Some(wrapper) => {
            let mut command = Command::new(wrapper);
            command.arg(compiler);
            command
        }
        None => Command::new(compiler),
    };
    command
        .env_remove(MODE)
        .env_remove(CHAINED)
        .env_remove(RECEIPTS)
        .env_remove(PACKAGES)
        .env_remove(LINTS);
    command
}

fn run_compiler(
    mut command: Command,
    lints: &std::collections::BTreeSet<String>,
    invocation: &str,
) -> Result<bool> {
    let mut child = command
        .args(flags::force(lints))
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().ok_or("missing compiler stderr pipe")?;
    let result = annotate(BufReader::new(stderr), &mut io::stderr().lock(), invocation);
    let status = child.wait()?;
    result?;
    Ok(status.success())
}

fn edition(args: &[OsString]) -> Result<Option<&str>> {
    let mut effective = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = arg.to_str().unwrap_or_default();
        if value == "--edition" {
            effective = Some(
                args.next()
                    .and_then(|arg| arg.to_str())
                    .ok_or("missing or non-UTF-8 rustc edition")?,
            );
        } else if let Some(value) = value.strip_prefix("--edition=") {
            effective = Some(value);
        }
    }
    Ok(effective)
}

fn annotate(mut stream: impl BufRead, output: &mut impl Write, invocation: &str) -> Result<()> {
    let mut line = Vec::new();
    while stream.read_until(b'\n', &mut line)? != 0 {
        if let Some(message) = tagged(&line, invocation) {
            serde_json::to_writer(&mut *output, &message)?;
            output.write_all(b"\n")?;
        } else {
            output.write_all(&line)?;
        }
        line.clear();
    }
    Ok(())
}

fn tagged(line: &[u8], invocation: &str) -> Option<Value> {
    let mut message: Value = serde_json::from_slice(line).ok()?;
    if message["$message_type"] != "diagnostic" {
        return None;
    }
    // Cargo preserves the diagnostic object in compiler-message events and its cache.
    message["checklist_invocation"] = invocation.into();
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rustcs_edition_spellings() {
        for (args, expected) in [
            (&["--crate-name", "example"][..], None),
            (&["--edition=2024"][..], Some("2024")),
            (&["--edition", "2021"][..], Some("2021")),
        ] {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(edition(&args).unwrap(), expected);
        }
        assert!(edition(&["--edition".into()]).is_err());
    }
}
