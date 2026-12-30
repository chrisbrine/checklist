use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    events::{Artifact, Event, Marker},
    lint_run,
    toolchain::Toolchain,
};
use crate::Result;

pub(super) const DIRECTORY: &str = "receipts";

#[derive(Deserialize, Serialize)]
pub(super) struct Receipt {
    metadata: String,
    identity: String,
    edition: Option<String>,
    lint_digest: String,
    invocation: String,
    out_dir: PathBuf,
    extra_filename: String,
}

impl Receipt {
    pub(super) fn compiled(
        args: &[OsString],
        identity: &str,
        edition: Option<&str>,
        lints: &BTreeSet<String>,
        invocation: String,
    ) -> Result<Option<Self>> {
        let (out_dir, codegen) = parse_compiled_options(args);
        let Some(metadata) = codegen.get("metadata") else {
            return Ok(None); // Cargo also asks rustc for version and target information.
        };
        Ok(Some(Self {
            metadata: (*metadata).into(),
            identity: identity.into(),
            edition: edition.map(str::to_owned),
            lint_digest: lint_run::digest(lints)?,
            invocation,
            out_dir: out_dir.ok_or("compiler invocation has no output directory")?,
            extra_filename: codegen
                .get("extra-filename")
                .filter(|suffix| !suffix.is_empty())
                .ok_or("compiler invocation has no extra filename")?
                .to_string(),
        }))
    }

    pub(super) fn publish(&self, cache: &Path) -> Result<()> {
        let key = lint_run::digest(self)?;
        fs::write(cache.join(DIRECTORY).join(&key), serde_json::to_vec(self)?)?;
        // Cargo attaches this marker to the unit's live or replayed compiler output.
        let marker = json!({
            "$message_type": "diagnostic", "message": "Checklist compiler receipt",
            "level": "note", "code": null, "spans": [], "children": [], "rendered": "",
            "checklist_invocation": self.invocation, "checklist_receipt": key,
        });
        let mut stderr = io::stderr().lock();
        serde_json::to_writer(&mut stderr, &marker)?;
        stderr.write_all(b"\n")?;
        Ok(())
    }

    fn read(cache: &Path, key: &str) -> Result<Option<Self>> {
        if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let file = match fs::File::open(cache.join(DIRECTORY).join(key)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let Ok(receipt) = serde_json::from_reader(file) else {
            return Ok(None);
        };
        Ok((lint_run::digest(&receipt)? == key).then_some(receipt))
    }

    fn matches_file(&self, path: &Path, build_script: bool) -> bool {
        if path.parent() != Some(self.out_dir.as_path()) {
            return false;
        }
        let hashed_name = if build_script { &self.out_dir } else { path };
        hashed_name
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&self.extra_filename))
    }
}

fn codegen_assignment<'a>(
    option: &'a str,
    options: &mut impl Iterator<Item = &'a str>,
) -> Option<(&'a str, &'a str)> {
    let assignment = if option == "-C" {
        options.next()?
    } else {
        option.strip_prefix("-C")?
    };
    assignment.split_once('=')
}

pub(super) fn missing(
    output: &[u8],
    directory: &Path,
    table: &Path,
    toolchain: &Toolchain,
    members: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut verified = BTreeMap::<String, Vec<Receipt>>::new();
    let mut digests = BTreeMap::new();
    let mut missing = BTreeSet::new();
    for line in std::str::from_utf8(output)?.lines() {
        match serde_json::from_str(line)? {
            Event::CompilerMessage {
                package_id,
                message,
            } if members.contains(&package_id) => {
                let marker = verified_marker(directory, table, toolchain, message, &mut digests)?;
                verified.entry(package_id).or_default().extend(marker);
            }
            Event::CompilerArtifact(Artifact {
                package_id,
                target,
                filenames,
                ..
            }) if members.contains(&package_id) => {
                consume_verified_artifact(
                    &mut verified,
                    &mut missing,
                    package_id,
                    (target.edition.as_str(), target.is_build_script()),
                    &filenames,
                );
            }
            _ => {}
        }
    }
    Ok(missing)
}

fn parse_compiled_options(args: &[OsString]) -> (Option<PathBuf>, BTreeMap<&str, &str>) {
    let mut options = args.iter().filter_map(|arg| arg.to_str());
    let mut codegen = BTreeMap::new();
    let mut out_dir = None;
    while let Some(option) = options.next() {
        if option == "--out-dir" {
            out_dir = options.next().map(PathBuf::from);
        }
        if let Some((key, value)) = codegen_assignment(option, &mut options) {
            codegen.insert(key, value);
        }
    }
    (out_dir, codegen)
}

fn consume_verified_artifact(
    verified: &mut BTreeMap<String, Vec<Receipt>>,
    missing: &mut BTreeSet<String>,
    package_id: String,
    (edition, is_build_script): (&str, bool),
    filenames: &[PathBuf],
) {
    let matching = verified.entry(package_id.clone()).or_default();
    let found = matching.iter().position(|receipt| {
        receipt.edition.as_deref() == Some(edition)
            && filenames
                .iter()
                .any(|path| receipt.matches_file(path, is_build_script))
    });
    if let Some(index) = found {
        matching.swap_remove(index);
    } else {
        missing.insert(package_id);
    }
}

fn verified_marker(
    directory: &Path,
    table: &Path,
    toolchain: &Toolchain,
    message: Marker,
    digests: &mut BTreeMap<Option<String>, String>,
) -> Result<Option<Receipt>> {
    let Some(key) = message.checklist_receipt else {
        return Ok(None);
    };
    let Some(receipt) = Receipt::read(directory, &key)? else {
        return Ok(None);
    };
    if message.checklist_invocation.as_deref() != Some(&receipt.invocation)
        || receipt.identity != toolchain.identity
    {
        return Ok(None);
    }
    if !digests.contains_key(&receipt.edition) {
        let lints = lint_run::forced_lints(
            table,
            || toolchain.compiler(),
            &toolchain.identity,
            receipt.edition.as_deref(),
        )?;
        digests.insert(receipt.edition.clone(), lint_run::digest(&lints)?);
    }
    Ok((digests[&receipt.edition] == receipt.lint_digest).then_some(receipt))
}
