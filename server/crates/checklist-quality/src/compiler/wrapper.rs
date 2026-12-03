use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::Result;

const MODE: &str = "CHECKLIST_QUALITY_COMPILER_WRAPPER";
const CHAINED: &str = "CHECKLIST_QUALITY_CHAINED_WRAPPER";

pub(in crate::compiler) fn configure(command: &mut Command) -> Result<()> {
    command
        .env(MODE, "1")
        .env("RUSTC_WRAPPER", std::env::current_exe()?);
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
    let mut command = match std::env::var_os(CHAINED) {
        Some(wrapper) => {
            let mut command = Command::new(wrapper);
            command.arg(compiler);
            command
        }
        None => Command::new(compiler),
    };
    let mut child = command
        .args(args)
        .env_remove(MODE)
        .env_remove(CHAINED)
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().ok_or("missing compiler stderr pipe")?;
    let invocation = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let result = annotate(
        BufReader::new(stderr),
        &mut io::stderr().lock(),
        &invocation,
    );
    let status = child.wait()?;
    result?;
    Ok(status.success())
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
