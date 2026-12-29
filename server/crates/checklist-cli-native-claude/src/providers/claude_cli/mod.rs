use checklist_cli_native_proof::cli::{ObservedRoot, canonical_id, proof_refused};
use serde::Deserialize;
use serde_json::Value;
use std::{io, path::PathBuf};
use uuid::Uuid;

mod arguments;
pub use arguments::verify_launch_arguments;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
struct Init {
    r#type: String,
    subtype: String,
    claude_code_version: String,
    session_id: String,
    cwd: PathBuf,
}

/// Read the launch's own stream-json initialization, captured by the supervisor.
/// The caller must obtain this frame on the launcher's protected stdout pipe,
/// and separately verify the process generation, allocation and isolated shim.
/// A matching JSON object alone supplies no proof of its source. Transcripts,
/// hooks running in the workspace, and environment IDs have no role.
pub fn root(event: Value, launch_id: Uuid) -> io::Result<ObservedRoot> {
    if !event.is_object() {
        return Err(proof_refused());
    }
    let event: Init = serde_json::from_value(event).map_err(|_| proof_refused())?;
    let conversation = canonical_id(&event.session_id)?;
    if event.r#type != "system"
        || event.subtype != "init"
        || !matches!(event.claude_code_version.as_str(), "2.1.304" | "2.1.334")
        || conversation != launch_id
        || !is_absolute_workspace(&event.cwd)
        || event
            .cwd
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation,
        workspace: event.cwd,
    })
}

fn is_absolute_workspace(path: &std::path::Path) -> bool {
    path.is_absolute() || path.to_str().is_some_and(|s| s.starts_with('/'))
}
