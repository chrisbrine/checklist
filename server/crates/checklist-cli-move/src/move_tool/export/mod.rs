mod capture;
mod inventory;
mod journals;
mod manifest;
mod paths;
mod projection;
mod sqlite;
mod streams;

use capture::Capture;
use clap::{Parser, Subcommand};
use paths::{Directory, c_name};
use ring::digest;
use serde::Serialize;
use sqlite::Database;
use std::{ffi::OsStr, io, path::PathBuf, process::ExitCode};

type Error = Box<dyn std::error::Error>;
type Result<T> = std::result::Result<T, Error>;

#[derive(Parser)]
#[command(bin_name = "checklist move", about = "Offline move tools")]
struct Move {
    #[command(subcommand)]
    command: MoveCommand,
}

#[derive(Subcommand)]
enum MoveCommand {
    /// Export an owned, verified Swift capture using an approved source fence.
    Export {
        /// Verified Swift backup directory. All components must be actual directories.
        #[arg(long)]
        capture: PathBuf,
        /// Operator-owned fence document outside the source capture.
        #[arg(long)]
        fence: PathBuf,
        /// SHA-256 of the fence document from the approved source freeze.
        #[arg(long)]
        fence_sha256: String,
        /// New directory on approved encrypted staging, outside the capture.
        #[arg(long)]
        output: PathBuf,
        /// Exact build identifier from the exporter build hand-in.
        #[arg(long)]
        exporter_build: String,
    },
}

/// Handle the offline move command after the private import dispatcher.
pub fn dispatch_export() -> Option<ExitCode> {
    let mut args = std::env::args_os();
    args.next();
    if args.next().as_deref() != Some(OsStr::new("move")) {
        return None;
    }
    let command = Move::parse_from(std::iter::once("checklist move".into()).chain(args)).command;
    let result = match command {
        MoveCommand::Export {
            capture,
            fence,
            fence_sha256,
            output,
            exporter_build,
        } => export(capture, fence, &fence_sha256, output, &exporter_build),
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Generic parse errors do not include original row keys or values.
            let error = public_error(error.as_ref());
            eprintln!("Checklist move export: {error}");
            ExitCode::FAILURE
        }
    })
}

fn export(
    root: PathBuf,
    fence: PathBuf,
    fence_digest: &str,
    output: PathBuf,
    build: &str,
) -> Result<()> {
    if build.is_empty()
        || build.len() > 128
        || !build
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(refusal("invalid exporter build identifier"));
    }
    let capture = Capture::open(&root, &fence, fence_digest)?;
    let db = Database::open(&capture.database.file)?;
    capture.verify_identity(&db)?;
    let output = Directory::new_output(&output, &capture.root)?;
    let rows = streams::export(&capture, &db, &output)?;
    let pending = c_name(format!(".manifest-{}.pending", uuid::Uuid::new_v4()))?;
    let file = output.create(&pending)?;
    let index = Database::scratch(&file)?;
    capture.managed(&db, &index, &output)?;
    manifest::write(&file, index, &capture, &rows, build)?;
    capture.check()?;
    output.publish_manifest(&pending)
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(serde_jcs::to_vec(value)?)
}

fn sha256(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

#[derive(Debug)]
struct Refusal(String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

fn refusal(text: impl Into<String>) -> Error {
    Box::new(Refusal(text.into()))
}

fn scoped(family: &str, id: &str, condition: &str) -> Error {
    let sanitized = id.chars().take(256).collect::<String>();
    refusal(format!("{family:?} {sanitized:?}: {condition}"))
}

fn public_error(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(e) = error.downcast_ref::<Refusal>() {
        return e.to_string();
    }
    if let Some(e) = error.downcast_ref::<io::Error>() {
        return format!("descriptor I/O failed ({})", e.kind());
    }
    if let Some(e) = error.downcast_ref::<serde_json::Error>() {
        return format!("invalid JSON at line {} column {}", e.line(), e.column());
    }
    "invalid or unsupported capture value".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_uses_utf16_property_order_and_lf_friendly_encoding() {
        let value = json!({"\u{e000}": -0.0, "\u{10000}": 1e-7, "escaped":"a\nb"});
        let expected = "{\"escaped\":\"a\\nb\",\"\u{10000}\":1e-7,\"\u{e000}\":0}";
        assert_eq!(canonical(&value).unwrap(), expected.as_bytes());
    }
}
