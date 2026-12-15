//! Locate the skill installer and build a report's one recovery instruction (CL-330), worded as
//! `overall_recovery` in `script/skill_install/recovery.py`, with absolute paths.

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

const INSTALLER: &str = "script/install_skill.py";
const NO_INSTALLER: &str = "run `python3 <Checklist checkout>/script/install_skill.py --apply` \
with the absolute path of a Checklist source checkout (no installer was found on this host)";
const NO_ROUTE: &str = "No supported skill discovery route is available on this host \
(Claude ~/.claude, Codex ~/.agents or ~/.codex, Gemini ~/.gemini/config); set one up, then";
/// Statuses that the installer resolves by installing or replacing the copy.
const UPDATES: [&str; 4] = ["missing", "stale", "unmanaged", "unverified"];
const SAFE_SHELL_BYTES: &[u8] = b"@%+=:,./-_";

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
            let script = checkout_root(&source).map(|root| root.join(INSTALLER));
            return Self {
                script: script.filter(|script| script.is_file()),
                source: Some(source),
            };
        }
        let script = receipt_installers
            .into_iter()
            .chain(checkouts.iter().map(|root| root.join(INSTALLER)))
            .find(|script| script.is_file());
        let source = script
            .as_deref()
            .and_then(checkout_root)
            .map(|root| root.join("skills/checklist"));
        Self { script, source }
    }

    fn run(&self) -> String {
        let (Some(script), Some(source)) = (&self.script, &self.source) else {
            return NO_INSTALLER.to_owned();
        };
        let (script, source) = (shell_word(script), shell_word(source));
        format!("run `python3 {script} --apply --source {source}`")
    }
}

/// Both `script/install_skill.py` and `skills/checklist` sit two levels below the checkout.
fn checkout_root(path: &Path) -> Option<&Path> {
    path.parent()?.parent()
}

/// Quote like Python's `shlex.quote`, so both languages print the same command.
fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let safe = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || SAFE_SHELL_BYTES.contains(&b));
    if safe {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}

/// None when every available host is current; otherwise one instruction that names every host
/// to install and every copy to review. `target` names the expected skill and contract.
pub(super) fn overall_recovery(
    rows: &[Value],
    installer: &Installer,
    target: &str,
) -> Option<String> {
    let run = installer.run();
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
            "Review, move or merge the local or unmanaged copies in {}, then {run} to install the matching Checklist skill ({target}){hosts}.",
            review.join(", ")
        )
    })
}

/// The container host cannot read a container user's home, so it names the checkout that
/// Nalgrove containers mount by absolute path.
pub(super) fn host_context_instruction(checkout: &str) -> String {
    format!(
        "Run `python3 {checkout}/{INSTALLER} --status` inside your workspace container (any folder) to inspect per-host skill availability and drift; the container host cannot read your home folder."
    )
}
