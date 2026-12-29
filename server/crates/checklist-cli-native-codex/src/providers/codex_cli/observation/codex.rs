use super::{ObservedRoot, canonical_id, proof_refused};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{
    io,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

// The legacy app-server receipt and exec event retain their original pin.
pub(super) const CODEX_VERSION: &str = "0.166.0-alpha.5.1";
const APP_SERVER_REQUEST_VERSION: &str = "0.173.0";

#[derive(Deserialize)]
struct Reply {
    id: u64,
    result: ResultBody,
}

#[derive(Deserialize)]
struct ResultBody {
    thread: Thread,
}

#[derive(Deserialize)]
struct Thread {
    id: String,
    cwd: PathBuf,
    path: PathBuf,
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    method: String,
    params: Parameters,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameters {
    cwd: PathBuf,
    #[serde(rename = "threadId")]
    thread_id: Option<String>,
    #[serde(default, deserialize_with = "explicit_bool")]
    ephemeral: Option<bool>,
}

fn explicit_bool<'de, D: Deserializer<'de>>(value: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(value).map(Some)
}

/// The request and reply must come from the supervisor's owned app-server pipes.
/// A start learns the identity from the reply; a resume must match its request.
pub(super) fn requested_root(
    version: &str,
    home: &Path,
    request: Value,
    reply: Value,
) -> io::Result<ObservedRoot> {
    if !matches!(version, CODEX_VERSION | APP_SERVER_REQUEST_VERSION) {
        return Err(proof_refused());
    }
    let request: Request = serde_json::from_value(request).map_err(|_| proof_refused())?;
    let expected = match (
        request.method.as_str(),
        request.params.thread_id,
        request.params.ephemeral,
    ) {
        ("thread/start", None, None) => None,
        ("thread/start", None, Some(false)) if version == APP_SERVER_REQUEST_VERSION => None,
        ("thread/resume", Some(id), None) => Some(canonical_id(&id)?),
        _ => return Err(proof_refused()),
    };
    let thread = read_thread(request.id, home, reply)?;
    let conversation = canonical_id(&thread.id)?;
    if expected.is_some_and(|id| id != conversation) || request.params.cwd != thread.cwd {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation,
        workspace: thread.cwd,
    })
}

pub(super) fn root(
    version: &str,
    request: u64,
    expected: Uuid,
    home: &Path,
    reply: Value,
) -> io::Result<ObservedRoot> {
    if version != CODEX_VERSION {
        return Err(proof_refused());
    }
    let thread = read_thread(request, home, reply)?;
    let conversation = canonical_id(&thread.id)?;
    if expected != conversation {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation,
        workspace: thread.cwd,
    })
}

fn read_thread(request: u64, home: &Path, reply: Value) -> io::Result<Thread> {
    if reply.get("error").is_some() {
        return Err(proof_refused());
    }
    let reply: Reply = serde_json::from_value(reply).map_err(|_| proof_refused())?;
    let thread = reply.result.thread;
    let conversation = canonical_id(&thread.id)?;
    let relative = thread
        .path
        .strip_prefix(home.join("sessions"))
        .map_err(|_| proof_refused())?;
    let name = relative.file_name().and_then(|value| value.to_str());
    let suffix = format!("-{conversation}.jsonl");
    if reply.id != request
        || !absolute_normal(home)
        || !absolute_normal(&thread.cwd)
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || !name.is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
    {
        return Err(proof_refused());
    }
    Ok(thread)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    r#type: String,
    thread_id: String,
}

/// Accept only the initial machine-readable event, never a transcript item.
/// Channel, launch generation and allocation checks remain with the 6A host.
pub(super) fn exec_root(
    version: &str,
    home: &Path,
    workspace: PathBuf,
    event: Value,
) -> io::Result<ObservedRoot> {
    let event: Started = serde_json::from_value(event).map_err(|_| proof_refused())?;
    if version != CODEX_VERSION
        || event.r#type != "thread.started"
        || !absolute_normal(home)
        || !absolute_normal(&workspace)
    {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation: canonical_id(&event.thread_id)?,
        workspace,
    })
}

fn absolute_normal(path: &Path) -> bool {
    let is_abs = path.is_absolute() || path.to_str().is_some_and(|s| s.starts_with('/'));
    is_abs
        && path.components().all(|part| {
            matches!(
                part,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

#[cfg(test)]
#[path = "codex/tests.rs"]
mod tests;
