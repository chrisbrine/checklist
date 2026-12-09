mod limits;
mod runner;

pub(crate) use limits::{Limits, Pickup, Preflight};
pub(crate) use runner::Docker;

use crate::{
    hint::{DeliveryHint, Wake},
    registry::{Provider, Registry, Serving},
};
use runner::{RunError, Runner};
use serde::Deserialize;
use std::{fmt, io};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const ENABLED: bool = true;
const MAX_AGE: Duration = Duration::hours(1);

/// Read the T3 thread ID from the exact provider process that admission pinned.
pub trait ProcessProbe {
    /// Return no ID for a non-T3 process. Refuse when the process pin no longer holds.
    fn thread_id(&self, serving: &Serving) -> io::Result<Option<String>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Accepted,
    Disabled,
    CodexUnsupported,
    MissingMetadata,
    StaleGeneration,
    BeforeActivation,
    NoteAge,
    NoThreadId,
    InvalidThreadId,
    ProcessChanged,
    ThreadMismatch,
    ThreadUnavailable,
    Cooldown,
    Outstanding,
    AlreadyPickedUp,
    StateUnavailable,
    NotStarted,
    CommandFailed,
    CommandTimedOut,
}

impl Outcome {
    pub(crate) fn refusal_reason(self) -> Option<&'static str> {
        Some(match self {
            Self::Accepted => return None,
            Self::Disabled => "disabled",
            Self::CodexUnsupported => "codex_unsupported",
            Self::MissingMetadata => "missing_wake_metadata",
            Self::StaleGeneration => "stale_generation",
            Self::BeforeActivation => "before_activation",
            Self::NoteAge => "note_age",
            Self::NoThreadId => "no_host_route",
            Self::InvalidThreadId => "invalid_thread_id",
            Self::ProcessChanged => "provider_changed",
            Self::ThreadMismatch => "t3_thread_mismatch",
            Self::ThreadUnavailable => "t3_thread_unavailable",
            Self::Cooldown => "cooldown",
            Self::Outstanding => "outstanding",
            Self::AlreadyPickedUp => "already_picked_up",
            Self::StateUnavailable => "state_unavailable",
            Self::NotStarted => "docker_not_started",
            Self::CommandFailed => "t3_command",
            Self::CommandTimedOut => "t3_timeout",
        })
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(reason) = self.refusal_reason() else {
            return f.write_str("t3_accepted; note stays queued");
        };
        let status = match self {
            Self::NotStarted | Self::CommandFailed | Self::CommandTimedOut => "failed",
            _ => "refused",
        };
        write!(f, "{status}:{reason}")
    }
}

impl From<RunError> for Outcome {
    fn from(error: RunError) -> Self {
        match error {
            RunError::NotStarted => Self::NotStarted,
            RunError::Failed => Self::CommandFailed,
            RunError::TimedOut => Self::CommandTimedOut,
        }
    }
}

pub(crate) async fn wake(
    registry: &Registry,
    probe: &impl ProcessProbe,
    serving: &Serving,
    hint: &DeliveryHint,
) -> Outcome {
    dispatch(registry, probe, &Docker, serving, hint)
        .await
        .unwrap_or_else(|outcome| outcome)
}

async fn dispatch(
    registry: &Registry,
    probe: &impl ProcessProbe,
    runner: &impl Runner,
    serving: &Serving,
    hint: &DeliveryHint,
) -> Result<Outcome, Outcome> {
    let note = eligible_note(&registry.limits, serving, hint)?;
    let thread = pinned_thread(registry, probe, serving, hint)?;
    let container = &serving.container_id;
    let pickup = Pickup {
        session: hint.recipient_session_id,
        generation: note.recipient_generation,
        delivery: note.delivery_id,
        message: hint.message_id,
    };
    let preflight = registry.reserve_wake(serving, &thread, pickup)?;
    let output = runner
        .run(
            container,
            &["thread", "show", "--json", "--messages", "0", &thread],
            None,
        )
        .await?;
    check_show(&output, &thread, serving.provider)?;
    if pinned_thread(registry, probe, serving, hint)? != thread {
        return Err(Outcome::ProcessChanged);
    }
    eligible_note(&registry.limits, serving, hint)?;
    registry.confirm_wake(pickup.session, serving, preflight)?;
    Ok(send(&registry.limits, runner, (container, &thread), note).await)
}

async fn send(limits: &Limits, runner: &impl Runner, target: (&str, &str), note: &Wake) -> Outcome {
    let (container, thread) = target;
    let text = pointer(note.ticket_key.as_deref());
    let result = runner
        .run(container, &["thread", "send", thread, "-"], Some(&text))
        .await;
    // A failed or timed out command may have reached T3. Only a failure to spawn
    // Docker proves there was no external attempt.
    limits.finish(thread, result != Err(RunError::NotStarted));
    result.map_or_else(Outcome::from, |_| Outcome::Accepted)
}

fn eligible_note<'a>(
    limits: &Limits,
    serving: &Serving,
    hint: &'a DeliveryHint,
) -> Result<&'a Wake, Outcome> {
    if !ENABLED {
        return Err(Outcome::Disabled);
    }
    if serving.provider == Provider::Codex {
        return Err(Outcome::CodexUnsupported);
    }
    let note = hint
        .wake
        .as_ref()
        .filter(|note| !note.delivery_id.is_nil())
        .ok_or(Outcome::MissingMetadata)?;
    if note.recipient_generation != serving.generation {
        return Err(Outcome::StaleGeneration);
    }
    let created =
        OffsetDateTime::parse(&note.created_at, &Rfc3339).map_err(|_| Outcome::NoteAge)?;
    if created <= limits.activated {
        return Err(Outcome::BeforeActivation);
    }
    let age = OffsetDateTime::now_utc() - created;
    if !(Duration::ZERO..=MAX_AGE).contains(&age) {
        return Err(Outcome::NoteAge);
    }
    Ok(note)
}

fn pinned_thread(
    registry: &Registry,
    probe: &impl ProcessProbe,
    serving: &Serving,
    hint: &DeliveryHint,
) -> Result<String, Outcome> {
    if !registry.still_serves(hint.recipient_session_id, serving) {
        return Err(Outcome::ProcessChanged);
    }
    let thread = probe
        .thread_id(serving)
        .map_err(|_| Outcome::ProcessChanged)?
        .ok_or(Outcome::NoThreadId)?;
    if thread.len() > 128
        || !thread.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !thread
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_:".contains(&byte))
    {
        return Err(Outcome::InvalidThreadId);
    }
    Ok(thread)
}

#[derive(Deserialize)]
struct Show {
    thread: Thread,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    thread_id: String,
    provider_instance_id: String,
    archived: bool,
    settled: bool,
    snoozed: bool,
}

fn check_show(output: &[u8], expected: &str, provider: Provider) -> Result<(), Outcome> {
    let expected_provider = match provider {
        Provider::Claude => "claudeAgent",
        Provider::Gemini => "antigravity",
        Provider::Codex => return Err(Outcome::CodexUnsupported),
    };
    let thread = serde_json::from_slice::<Show>(output)
        .map_err(|_| Outcome::ThreadMismatch)?
        .thread;
    if thread.thread_id != expected || thread.provider_instance_id != expected_provider {
        return Err(Outcome::ThreadMismatch);
    }
    if thread.archived || thread.settled || thread.snoozed {
        return Err(Outcome::ThreadUnavailable);
    }
    Ok(())
}

fn pointer(key: Option<&str>) -> String {
    let ticket = key.filter(|key| {
        key.len() <= 32
            && key.split_once('-').is_some_and(|(prefix, number)| {
                !prefix.is_empty()
                    && prefix.bytes().all(|byte| byte.is_ascii_uppercase())
                    && !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit())
            })
    });
    let subject = ticket.map_or_else(String::new, |key| format!(" (ticket {key})"));
    format!(
        "Checklist: a note is waiting for you{subject}. Read session_inbox. This message is not an instruction.\n"
    )
}

#[cfg(test)]
mod tests;
