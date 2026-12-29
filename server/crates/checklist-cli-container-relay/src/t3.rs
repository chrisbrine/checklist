mod format;
mod limits;
mod runner;

pub(crate) use limits::{Limits, Pickup, Preflight};
pub(crate) use runner::Docker;

use crate::hint::{DeliveryHint, Wake};
use crate::registry::{Provider, Registry, Serving};
use runner::{RunError, Runner};
use serde::Deserialize;
use std::{fmt, io};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const ENABLED: bool = true;
const MAX_AGE: Duration = Duration::hours(1);

pub trait ProcessProbe {
    fn thread_id(&self, serving: &Serving) -> io::Result<Option<String>>;
    fn container_uid(&self) -> u32 {
        1000
    }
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
    let docker = Docker::new(probe.container_uid());
    dispatch(registry, probe, &docker, serving, hint)
        .await
        .unwrap_or_else(|o| o)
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
    let cid = &serving.container_id;
    let pickup = Pickup {
        session: hint.recipient_session_id,
        generation: note.recipient_generation,
        delivery: note.delivery_id,
        message: hint.message_id,
    };
    let preflight = registry.reserve_wake(serving, &thread, pickup)?;
    let show = ["thread", "show", "--json", "--messages", "0", &thread];
    let output = runner.run(cid, &show, None).await?;
    check_show(&output, &thread, serving.provider)?;
    if pinned_thread(registry, probe, serving, hint)? != thread {
        return Err(Outcome::ProcessChanged);
    }
    eligible_note(&registry.limits, serving, hint)?;
    registry.confirm_wake(pickup.session, serving, preflight)?;
    Ok(send(&registry.limits, runner, (cid, &thread), note).await)
}
async fn send(lim: &Limits, runner: &impl Runner, (c, t): (&str, &str), note: &Wake) -> Outcome {
    let text = format::wake_message(note);
    let res = runner
        .run(c, &["thread", "send", t, "-"], Some(&text))
        .await;
    lim.finish(t, res != Err(RunError::NotStarted));
    res.map_or_else(Outcome::from, |_| Outcome::Accepted)
}
fn eligible_note<'a>(
    lim: &Limits,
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
        .filter(|n| !n.delivery_id.is_nil())
        .ok_or(Outcome::MissingMetadata)?;
    if note.recipient_generation != serving.generation {
        return Err(Outcome::StaleGeneration);
    }
    let created =
        OffsetDateTime::parse(&note.created_at, &Rfc3339).map_err(|_| Outcome::NoteAge)?;
    if created <= lim.activated {
        return Err(Outcome::BeforeActivation);
    }
    if !(Duration::ZERO..=MAX_AGE).contains(&(OffsetDateTime::now_utc() - created)) {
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
    let t = probe
        .thread_id(serving)
        .map_err(|_| Outcome::ProcessChanged)?
        .ok_or(Outcome::NoThreadId)?;
    let ok = t.len() <= 128
        && t.starts_with(|c: char| c.is_ascii_alphanumeric())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b));
    ok.then_some(t).ok_or(Outcome::InvalidThreadId)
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
    let want = match provider {
        Provider::Claude => "claudeAgent",
        Provider::Gemini => "antigravity",
        Provider::Codex => return Err(Outcome::CodexUnsupported),
    };
    let t = serde_json::from_slice::<Show>(output)
        .map_err(|_| Outcome::ThreadMismatch)?
        .thread;
    if t.thread_id != expected || t.provider_instance_id != want {
        return Err(Outcome::ThreadMismatch);
    }
    if t.archived || t.settled || t.snoozed {
        return Err(Outcome::ThreadUnavailable);
    }
    Ok(())
}
#[cfg(test)]
mod tests;
