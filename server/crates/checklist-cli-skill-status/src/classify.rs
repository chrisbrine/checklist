//! Classify one host's skill folder like `script/skill_install/plan.py`. Without a known expected
//! source a receipted copy is `unverified`, never `current`. `discoverable` means that the
//! folder's `SKILL.md` names the checklist skill.

use super::Contract;
use super::host::Route;
use super::tree::{
    Expected, Files, SKILL_NAME, parse_file_map, read_receipt, skill_name, tree_files, tree_hash,
};
use serde_json::{Map, Value, json};
use std::{fs, path::Path};

const LINK_REASON: &str = "the target is a link or not a folder; not managed by this script";
const NOT_CHECKLIST: &str = "no receipt and SKILL.md does not name checklist";
const UNKNOWN_SOURCE: &str = "no expected skill source is known (no CHECKLIST_SKILL_SOURCE, \
receipt installer or Checklist checkout), so the content cannot be compared";

/// The state of one host's skill folder.
enum State {
    /// Not inspected or not managed here: `unavailable`, `foreign`, `unreadable` or
    /// `unreadable_receipt`, with the reason.
    Blocked(&'static str, String),
    Missing,
    Unmanaged,
    LocallyModified,
    Current,
    Stale(String),
    Unverified,
    /// A linked checklist skill: whether it matches the expected skill, when one is known.
    Symlinked(Option<bool>),
}

impl State {
    fn name(&self) -> &'static str {
        match self {
            Self::Blocked(name, _) => name,
            Self::Missing => "missing",
            Self::Unmanaged => "unmanaged",
            Self::LocallyModified => "locally_modified",
            Self::Current => "current",
            Self::Stale(_) => "stale",
            Self::Unverified => "unverified",
            Self::Symlinked(_) => "symlinked",
        }
    }

    fn availability(&self) -> &'static str {
        match self {
            Self::Blocked(..) => "unavailable",
            Self::Missing => "missing",
            Self::LocallyModified => "modified",
            Self::Current | Self::Symlinked(Some(true)) => "available",
            Self::Unverified | Self::Symlinked(None) => "unverified",
            Self::Unmanaged | Self::Stale(_) | Self::Symlinked(Some(false)) => "drifted",
        }
    }

    fn reason(&self) -> String {
        match self {
            Self::Blocked(_, reason) | Self::Stale(reason) => reason.clone(),
            Self::Missing => "no skill folder".into(),
            Self::Unmanaged => "no receipt; SKILL.md names the checklist skill".into(),
            Self::LocallyModified => "the files differ from the receipt (a user change)".into(),
            Self::Current => "the receipt, digest and contract match the expected skill".into(),
            Self::Unverified | Self::Symlinked(None) => UNKNOWN_SOURCE.into(),
            Self::Symlinked(Some(_)) => "a linked checklist skill; not managed directly".into(),
        }
    }
}

/// One host's report row.
pub(super) fn inspect_route(
    route: &Route,
    expected: Option<&Expected>,
    contract: Contract<'_>,
) -> Value {
    let mut row = route.facts.clone();
    row.insert("discoverable".into(), json!(false));
    let state = match route.unavailable_reason {
        Some(reason) => State::Blocked("unavailable", reason.into()),
        None => classify(&route.target, expected, contract, &mut row),
    };
    let contract_match = matches!(state, State::Current | State::Symlinked(Some(true)));
    row.extend([
        ("status".into(), json!(state.name())),
        ("availability".into(), json!(state.availability())),
        ("contract_match".into(), json!(contract_match)),
        ("reason".into(), json!(state.reason())),
    ]);
    Value::Object(row)
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || (meta.file_attributes() & 0x0400 != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn classify(
    target: &Path,
    expected: Option<&Expected>,
    contract: Contract<'_>,
    row: &mut Map<String, Value>,
) -> State {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return State::Missing;
    };
    if is_link(&meta) {
        return classify_link(target, expected, row);
    }
    if !meta.is_dir() {
        return State::Blocked("foreign", LINK_REASON.into());
    }
    let files = match tree_files(target) {
        Ok(files) => files,
        Err(error) => return State::Blocked("unreadable", error),
    };
    let names_checklist = skill_name(target).as_deref() == Some(SKILL_NAME);
    row.insert("skill_digest".into(), json!(tree_hash(&files)));
    row.insert("discoverable".into(), json!(names_checklist));
    match read_receipt(target) {
        Ok(Some(receipt)) => classify_receipted(&receipt, &files, expected, contract, row),
        Ok(None) if names_checklist => State::Unmanaged,
        Ok(None) => State::Blocked("foreign", NOT_CHECKLIST.into()),
        Err(error) => State::Blocked("unreadable_receipt", error),
    }
}

/// A link is reported, never managed: compare the linked skill with the expected one.
fn classify_link(
    target: &Path,
    expected: Option<&Expected>,
    row: &mut Map<String, Value>,
) -> State {
    let linked = resolve_link_target(target)
        .filter(|folder| skill_name(folder).as_deref() == Some(SKILL_NAME));
    let Some(files) = linked.as_deref().and_then(|folder| tree_files(folder).ok()) else {
        return State::Blocked("foreign", LINK_REASON.into());
    };
    let digest = tree_hash(&files);
    let matched = expected.map(|expected| expected.digest == digest);
    row.insert("skill_digest".into(), json!(digest));
    row.insert("discoverable".into(), json!(true));
    State::Symlinked(matched)
}

fn resolve_link_target(target: &Path) -> Option<std::path::PathBuf> {
    if let Ok(resolved) = fs::canonicalize(target) {
        return Some(resolved);
    }
    #[cfg(windows)]
    if let Ok(dest) = fs::read_link(target) {
        let joined = if dest.is_absolute() {
            dest
        } else {
            target.parent().unwrap_or(Path::new("")).join(dest)
        };
        return fs::canonicalize(joined).ok();
    }
    None
}

fn classify_receipted(
    receipt: &Value,
    files: &Files,
    expected: Option<&Expected>,
    contract: Contract<'_>,
    row: &mut Map<String, Value>,
) -> State {
    let Some(receipt_files) = parse_file_map(receipt.get("files")) else {
        return State::Blocked("unreadable_receipt", "receipt has no file hash map".into());
    };
    let (version, installed) = (&receipt["skill_version"], &receipt["server_contract"]);
    row.insert("installed_skill_version".into(), version.clone());
    row.insert("installed_server_contract".into(), installed.clone());
    if *files != receipt_files {
        return State::LocallyModified;
    }
    if installed["server_version"] != contract.server_version
        || installed["mcp_protocol"] != contract.mcp_protocol
    {
        let reason = "the receipt server contract differs from the current contract";
        return State::Stale(reason.into());
    }
    match expected {
        None => State::Unverified,
        Some(expected) if expected.digest == tree_hash(files) => State::Current,
        Some(expected) => State::Stale(format!(
            "the installed skill digest differs from the expected source {}",
            expected.source.display()
        )),
    }
}
