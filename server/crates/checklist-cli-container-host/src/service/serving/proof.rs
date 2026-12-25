//! The conversation proof of each call on a container channel.
//!
//! The provider gets the code of a refusal and the next step. The log gets the reason, and how
//! long the call waited (CL-820). A call that waits is refused here, when its last look found
//! nothing, or by the front end, when it has no room or no time for one more look. The front end
//! reports a call that an operating error stopped, also one in the proof.

use super::{Channel, Sessions};
use crate::{
    Refusal,
    admission::ProviderKind,
    contained,
    conversation::{self, ClaudeSearch, Patience},
    journal::log,
    procfs::Process,
};
use checklist_cli_container_relay::ConversationTarget;
use checklist_client::commands::mcp::{channel::ATTACHMENT_BUDGET, host_thread};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A call without a proved conversation.
#[derive(Debug)]
pub(super) struct Unproven {
    pub(super) refusal: Refusal,
    reason: &'static str,
    waited: Duration,
}

impl Unproven {
    fn missing(reason: &'static str) -> Self {
        Self {
            reason,
            ..Self::from(Refusal::NoSessionId)
        }
    }
}

impl From<Refusal> for Unproven {
    fn from(refusal: Refusal) -> Self {
        Self {
            refusal,
            reason: "see the code",
            waited: Duration::ZERO,
        }
    }
}

impl From<std::io::Error> for Unproven {
    #[track_caller]
    fn from(error: std::io::Error) -> Self {
        Refusal::from(error).into()
    }
}

/// The conversation that `request` belongs to, by the rule of its provider.
pub(super) fn conversation(
    sessions: &Sessions<'_>,
    request: &Value,
) -> Result<ConversationTarget, Refusal> {
    let started = Instant::now();
    prove(sessions, request).map_err(|unproven| {
        let refusal = unproven.refusal;
        if !matches!(refusal, Refusal::ProofPending | Refusal::Unavailable) {
            let waited = unproven.waited.max(started.elapsed());
            log_refusal(sessions.channel, refusal.code(), waited, unproven.reason);
        }
        refusal
    })
}

/// One line for each refused call. The two codes that say nothing about the proof have another name.
pub(super) fn log_refusal(channel: &Channel, code: &str, waited: Duration, reason: &str) {
    let unsent = matches!(code, "CHECKLIST_UNAVAILABLE" | "HOST_UNAVAILABLE");
    let what = if unsent { "call" } else { "conversation proof" };
    let (provider, container) = (channel.provider, &channel.container.name);
    let waited = waited.as_millis();
    log(format_args!(
        "{what} refused code={code} provider={provider:?} container={container} waited_ms={waited} reason={reason}"
    ));
}

fn prove(sessions: &Sessions<'_>, request: &Value) -> Result<ConversationTarget, Unproven> {
    let channel = sessions.channel;
    if channel.read_only {
        return Ok(ConversationTarget::root(
            super::super::read_only::conversation_id(
                &channel.container.name,
                &sessions.workspace.path,
            ),
        ));
    }
    if let Some(shared) = &sessions.workspace.shared {
        let thread = required_thread(request)?;
        shared.check(thread)?;
        return Ok(ConversationTarget::root(thread));
    }
    let process = Process::new(&channel.proc, channel.parent.0);
    match channel.provider {
        ProviderKind::Claude => sessions.claude.prove(&process, request),
        ProviderKind::Codex => codex(&process, request).map(ConversationTarget::root),
        ProviderKind::Gemini => Ok(conversation::gemini::prove(&process, request)?),
    }
}

/// How long a Claude call waits for its transcript line. Of the 156 calls of one day that the
/// host refused after 8 s, 119 had their line within 20 s and 155 within 45 s (CL-820). The
/// window of a call is 60 s, so the rest is for the enrollment and the server.
const PATIENCE: Patience = Patience {
    pinned: Duration::from_secs(8),
    refused: Duration::from_secs(45),
};
/// No room for one more search: a single look decides, and the pinned conversation cannot stand in.
const AT_ONCE: Patience = Patience {
    pinned: Duration::MAX,
    refused: Duration::ZERO,
};
/// The most searches that one channel keeps. The front end lets 64 calls wait; the others belong
/// to calls that the client cancelled.
const MAX_SEARCHES: usize = 256;
/// No call lives longer than this, so an older search belongs to a cancelled one.
const FORGOTTEN: Duration = ATTACHMENT_BUDGET;

/// The Claude calls of one channel that wait for their proof, and the conversation that the last
/// proof found.
pub(super) struct ClaudeCalls {
    pub(super) patience: Patience,
    pinned: Cell<Option<Uuid>>,
    searches: RefCell<BTreeMap<String, ClaudeSearch>>,
}

impl Default for ClaudeCalls {
    fn default() -> Self {
        Self {
            patience: PATIENCE,
            pinned: Cell::default(),
            searches: RefCell::default(),
        }
    }
}

impl ClaudeCalls {
    /// An earlier look for this call found nothing yet.
    pub(super) fn wait_for(&self, request: &Value) -> bool {
        tool_use(request).is_some_and(|id| self.searches.borrow().contains_key(id))
    }

    /// Look once for the session whose transcript holds this call's `tool_use` ID.
    fn prove(&self, process: &Process, request: &Value) -> Result<ConversationTarget, Unproven> {
        let id = tool_use(request)
            .ok_or_else(|| Unproven::missing("the call carries no valid tool_use ID"))?;
        let dir = contained::open_dir(&process.root(), &transcripts(process)?)
            .map_err(|_| Unproven::missing("this working directory has no transcript folder"))?;
        let mut searches = self.searches.borrow_mut();
        searches.retain(|_, search| search.waited() < FORGOTTEN);
        let room = searches.len() < MAX_SEARCHES || searches.contains_key(id);
        let mut single = ClaudeSearch::default();
        let (search, patience) = if room {
            (searches.entry(id.to_owned()).or_default(), self.patience)
        } else {
            (&mut single, AT_ONCE)
        };
        let dir = contained::descriptor_path(&dir);
        let found = search.look((&dir, id), self.pinned.get(), patience);
        if found == Err(Refusal::ProofPending) {
            return Err(Refusal::ProofPending.into());
        }
        let waited = search.waited();
        searches.remove(id);
        self.finish(found, waited)
    }

    fn finish(
        &self,
        found: Result<ConversationTarget, Refusal>,
        waited: Duration,
    ) -> Result<ConversationTarget, Unproven> {
        let target = found.map_err(|refusal| Unproven {
            refusal,
            reason: match refusal {
                Refusal::TranscriptLimit => {
                    "a transcript folder or a subagent folder has more entries than one look may read"
                }
                _ => "no single transcript holds the call, and no proved conversation can stand in",
            },
            waited,
        })?;
        if target.subagent.is_none() {
            self.pinned.set(Some(target.conversation));
        }
        if waited >= self.patience.pinned {
            let waited = waited.as_millis();
            log(format_args!(
                "conversation proof came late waited_ms={waited}"
            ));
        }
        Ok(target)
    }
}

fn tool_use(request: &Value) -> Option<&str> {
    let id = request["params"]["_meta"]["claudecode/toolUseId"].as_str()?;
    checklist_cli_container_relay::claude_transcripts::valid_tool_use_id(id).then_some(id)
}

/// The folder in which Claude Code keeps the transcripts of its working directory.
fn transcripts(process: &Process) -> Result<String, Refusal> {
    let config = match process.environment("CLAUDE_CONFIG_DIR")? {
        Some(dir) => dir,
        None => format!("{}/.claude", conversation::process_home(process)?),
    };
    let slug = conversation::claude_slug(&process.cwd()?);
    Ok(format!("{}/projects/{slug}", config.trim_end_matches('/')))
}

/// The Codex thread whose rollout file the provider holds open. Codex opens that file before the
/// first call of a turn, so there is nothing to wait for.
fn codex(process: &Process, request: &Value) -> Result<Uuid, Unproven> {
    if process.codex_shared_parent()? {
        return Err(Refusal::UnknownProcess.into());
    }
    let thread = request_thread(request, Refusal::NoSessionId)?;
    let codex_home = conversation::codex_workspace::codex_home(process)?;
    let open = process.descriptor_targets()?;
    conversation::codex_rollout(&open, &codex_home, thread).map_err(|refusal| match refusal {
        Refusal::NoSessionId if thread.is_some() => {
            Unproven::missing("Codex does not hold the rollout of the named thread open")
        }
        Refusal::NoSessionId => Unproven::missing("Codex holds no rollout open"),
        refusal => refusal.into(),
    })
}

pub(super) fn required_thread(request: &Value) -> Result<Uuid, Refusal> {
    request_thread(request, Refusal::CodexThreadRequired)?.ok_or(Refusal::CodexThreadRequired)
}

fn request_thread(request: &Value, refusal: Refusal) -> Result<Option<Uuid>, Refusal> {
    let bytes = serde_json::to_vec(request).map_err(|_| refusal)?;
    host_thread(&bytes).map_err(|_| refusal)
}

pub(super) fn register_live(
    ch: &super::Channel,
    registry: &checklist_cli_container_relay::Registry,
    session: &checklist_client::commands::mcp::channel::SharedEnrollment,
) -> Option<checklist_cli_container_relay::Registration> {
    use checklist_cli_container_relay::{Provider, Serving};
    use checklist_cli_native_proof::desktop::NativeRecipient;
    if ch.read_only {
        return None;
    }
    NativeRecipient::enrolled(&session.enrolled).map(|r| {
        let provider = match ch.provider {
            ProviderKind::Claude => Provider::Claude,
            ProviderKind::Codex => Provider::Codex,
            ProviderKind::Gemini => Provider::Gemini,
        };
        registry.register(
            r.session,
            Serving {
                shim_pid: ch.shim.0,
                provider_pid: ch.parent.0,
                provider_start: ch.parent.1.start,
                container_id: ch.container.id.clone(),
                t3_container: ch.container.name == "t3code",
                provider,
                generation: r.generation,
            },
        )
    })
}
