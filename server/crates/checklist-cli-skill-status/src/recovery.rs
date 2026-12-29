//! Locate the skill installer and build a report's one recovery instruction (CL-330), worded as
//! `overall_recovery` in `script/skill_install/recovery.py`, with absolute paths. Every command
//! names the live server contract, so the installer writes the receipt that this shim compares
//! (CL-683).

use super::Contract;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

const INSTALLER: &str = "script/install_skill.py";
const NO_INSTALLER: &str = "with the absolute path of a Checklist source checkout \
(no installer was found on this host)";
const NO_ROUTE: &str = "No supported skill discovery route is available on this host \
(Claude ~/.claude, Codex ~/.agents or ~/.codex, Gemini ~/.gemini/config); set one up, then";
/// Statuses that the installer resolves by installing or replacing the copy.
const UPDATES: [&str; 4] = ["missing", "stale", "unmanaged", "unverified"];
const SAFE_SHELL_BYTES: &[u8] = b"@%+=:,./-_";

fn installer_path(root: &Path) -> PathBuf {
    root.join("script").join("install_skill.py")
}

fn skill_source_path(root: &Path) -> PathBuf {
    root.join("skills").join("checklist")
}

/// The installer and the skill source it installs, as `install_skill.py` resolves them.
pub(super) struct Installer {
    pub(super) script: Option<PathBuf>,
    pub(super) source: Option<PathBuf>,
}

impl Installer {
    /// The configured source wins; otherwise the first existing installer that a receipt
    /// records or a known checkout holds, with its checkout's `skills/checklist`.
    pub(super) fn locate(
        configured: Option<&Path>,
        receipt_installers: Vec<PathBuf>,
        checkouts: &[&Path],
    ) -> Self {
        if let Some(source) = configured {
            let source = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
            let script = checkout_root(&source).map(installer_path);
            return Self {
                script: script.filter(|script| script.is_file()),
                source: Some(source),
            };
        }
        let script = receipt_installers
            .into_iter()
            .chain(checkouts.iter().map(|root| installer_path(root)))
            .find(|script| script.is_file());
        let source = script
            .as_deref()
            .and_then(checkout_root)
            .map(skill_source_path);
        Self { script, source }
    }

    fn run(&self, contract: Contract<'_>) -> String {
        let options = contract_options(contract);
        let (Some(script), Some(source)) = (&self.script, &self.source) else {
            return format!(
                "run `python3 <Checklist checkout>/{INSTALLER} --apply{options}` {NO_INSTALLER}"
            );
        };
        let script = shell_word(&script.to_string_lossy());
        let source = shell_word(&source.to_string_lossy());
        format!("run `python3 {script} --apply --source {source}{options}`")
    }
}

/// The options that make the installer match the live contract, as `command_options` in
/// `script/skill_install/cli.py` repeats them.
fn contract_options(contract: Contract<'_>) -> String {
    let version = shell_word(contract.server_version);
    let protocol = shell_word(contract.mcp_protocol);
    format!(" --server-version {version} --mcp-protocol {protocol}")
}

/// Both `script/install_skill.py` and `skills/checklist` sit two levels below the checkout.
fn checkout_root(path: &Path) -> Option<&Path> {
    path.parent()?.parent()
}

/// Quote like Python's `shlex.quote`, so both languages print the same command.
fn shell_word(text: &str) -> String {
    let safe = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || SAFE_SHELL_BYTES.contains(&b));
    if safe {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}

/// None when every available host is current; otherwise one instruction that names every host
/// to install and every copy to move aside. `target` names the expected skill and contract.
pub(super) fn overall_recovery(
    rows: &[Value],
    installer: &Installer,
    contract: Contract<'_>,
    target: &str,
) -> Option<String> {
    let run = installer.run(contract);
    let available: Vec<&Value> = rows
        .iter()
        .filter(|row| row["route_available"] == true)
        .collect();
    if available.is_empty() {
        return Some(format!("{NO_ROUTE} {run}."));
    }
    let update = |row: &&&Value| UPDATES.iter().any(|status| row["status"] == *status);
    let hosts: Vec<&str> = available
        .iter()
        .filter(update)
        .filter_map(|row| row["host"].as_str())
        .collect();
    let review: Vec<&str> = available
        .iter()
        .filter(|row| !update(row) && row["contract_match"] != true)
        .filter_map(|row| row["path"].as_str())
        .collect();
    let hosts = match hosts.as_slice() {
        [] if review.is_empty() => return None,
        [] => String::new(),
        hosts => format!(" for {}", hosts.join(", ")),
    };
    Some(if review.is_empty() {
        format!("To install the matching Checklist skill ({target}){hosts}, {run}.")
    } else {
        format!(
            "Move the local or unmanaged copies in {} out of the skill folder (to the Trash, or elsewhere to keep edits; the installer never replaces them), then {run} to install the matching Checklist skill ({target}){hosts}.",
            review.join(", ")
        )
    })
}

/// The container host cannot read a container user's home, so it names the checkout that
/// Nalgrove containers mount by absolute path and the live contract to compare with.
pub(super) fn host_context_instruction(checkout: &str, contract: Contract<'_>) -> String {
    let options = contract_options(contract);
    format!(
        "Run `python3 {checkout}/{INSTALLER} --status{options}` inside your workspace container (any folder) to inspect per-host skill availability and drift; the container host cannot read your home folder."
    )
}
