use super::{ObservedRoot, canonical_id, proof_refused};
use serde::Deserialize;
use serde_json::Value;
use std::{io, path::PathBuf};
use uuid::Uuid;

pub(super) const VERSION: &str = "2.1.304";

#[derive(Deserialize)]
struct Init {
    r#type: String,
    subtype: String,
    claude_code_version: String,
    session_id: String,
    cwd: PathBuf,
}

/// Read the launch's own stream-json initialization, captured by the supervisor.
/// Transcripts, hooks running in the workspace, and environment IDs have no role.
pub(super) fn root(event: Value, launch_id: Uuid) -> io::Result<ObservedRoot> {
    let event: Init = serde_json::from_value(event).map_err(|_| proof_refused())?;
    let conversation = canonical_id(&event.session_id)?;
    if event.r#type != "system"
        || event.subtype != "init"
        || event.claude_code_version != VERSION
        || conversation != launch_id
    {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation,
        workspace: event.cwd,
    })
}
