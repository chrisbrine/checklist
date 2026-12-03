//! Independent observations from the registered Mac lifecycle observer.

use super::{DispatchError, Target};
use checklist_client::commands::Machine;
use serde_json::{Value, json};

pub struct Bound<'a, T> {
    pub target: &'a Target,
    pub evidence: T,
}

pub enum Process<'a> {
    Gone { digest: &'a str },
    Replaced { digest: &'a str },
    Present,
    Shared,
    Unavailable,
}

pub enum Registry<'a> {
    Absent { digest: &'a str },
    Replaced { digest: &'a str },
    Present,
    Unavailable,
}

/// The caller observes the process lifecycle and the independent provider
/// registry at the same native registration. A mismatched witness is unknown.
pub async fn record(
    machine: &Machine,
    target: &Target,
    process: Bound<'_, Process<'_>>,
    registry: Bound<'_, Registry<'_>>,
) -> Result<Value, DispatchError> {
    let process = if process.target == target {
        match process.evidence {
            Process::Gone { digest } => proof("gone", digest),
            Process::Replaced { digest } => proof("replaced", digest),
            Process::Present => json!({"state":"present"}),
            Process::Shared => json!({"state":"shared"}),
            Process::Unavailable => json!({"state":"unavailable"}),
        }
    } else {
        json!({"state":"unavailable"})
    };
    let registry = if registry.target == target {
        match registry.evidence {
            Registry::Absent { digest } => proof("absent", digest),
            Registry::Replaced { digest } => proof("replaced", digest),
            Registry::Present => json!({"state":"present"}),
            Registry::Unavailable => json!({"state":"unavailable"}),
        }
    } else {
        json!({"state":"unavailable"})
    };
    let mut response = machine.observations(json!({
        "target":target.wire(),"observation":{"kind":"closure","process":process,"registry":registry},
    })).await?;
    response
        .get_mut("data")
        .map(Value::take)
        .ok_or(DispatchError::InvalidReceipt)
}

fn proof(state: &str, digest: &str) -> Value {
    if digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        json!({"state":state,"digest":digest})
    } else {
        json!({"state":"unavailable"})
    }
}
