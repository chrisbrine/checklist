//! Independent observations from the registered Mac lifecycle observer.

use super::{DispatchError, Target};
use checklist_client::commands::Machine;
use serde_json::{Value, json};

pub(crate) struct Bound<'a, T> {
    pub(crate) target: &'a Target,
    pub(crate) evidence: T,
}

pub(crate) enum Process<'a> {
    Gone {
        digest: &'a str,
    },
    #[cfg(target_os = "macos")]
    Replaced {
        digest: &'a str,
    },
    #[cfg(target_os = "macos")]
    Present,
    Shared,
    #[cfg(target_os = "macos")]
    Unavailable,
}

pub(crate) enum Registry<'a> {
    Absent {
        digest: &'a str,
    },
    #[cfg(target_os = "macos")]
    Replaced {
        digest: &'a str,
    },
    Present,
    #[cfg(target_os = "macos")]
    Unavailable,
}

/// The caller observes the process lifecycle and the independent provider
/// registry at the same native registration. A mismatched witness is unknown.
pub(crate) async fn record(
    machine: &Machine,
    target: &Target,
    process: Bound<'_, Process<'_>>,
    registry: Bound<'_, Registry<'_>>,
) -> Result<Value, DispatchError> {
    let process = if process.target == target {
        match process.evidence {
            Process::Gone { digest } => proof("gone", digest),
            #[cfg(target_os = "macos")]
            Process::Replaced { digest } => proof("replaced", digest),
            #[cfg(target_os = "macos")]
            Process::Present => json!({"state":"present"}),
            Process::Shared => json!({"state":"shared"}),
            #[cfg(target_os = "macos")]
            Process::Unavailable => json!({"state":"unavailable"}),
        }
    } else {
        json!({"state":"unavailable"})
    };
    let registry = if registry.target == target {
        match registry.evidence {
            Registry::Absent { digest } => proof("absent", digest),
            #[cfg(target_os = "macos")]
            Registry::Replaced { digest } => proof("replaced", digest),
            Registry::Present => json!({"state":"present"}),
            #[cfg(target_os = "macos")]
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
