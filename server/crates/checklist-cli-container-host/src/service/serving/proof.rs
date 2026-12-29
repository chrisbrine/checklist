//! Conversation proof for each call on a container channel (CL-820).
use super::{Channel, Sessions};
use crate::admission::ProviderKind;
use crate::conversation::{self, ClaudeSearch, Patience};
use crate::journal::log;
use crate::procfs::Process;
use crate::{Refusal, contained};
use checklist_cli_container_relay::ConversationTarget;
use checklist_client::commands::mcp::{channel::ATTACHMENT_BUDGET, host_thread_value};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;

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
pub(super) async fn conversation(
    s: &Sessions<'_>,
    request: &Value,
) -> Result<ConversationTarget, Refusal> {
    if s.channel.read_only {
        let id =
            super::super::read_only::conversation_id(&s.channel.container.name, &s.workspace.path);
        return Ok(ConversationTarget::root(id));
    }
    let (ch, sh, cl, req) = (
        Arc::clone(s.channel),
        s.workspace.shared.clone(),
        Arc::clone(&s.claude),
        request.clone(),
    );
    let res = tokio::task::spawn_blocking(move || {
        let t = Instant::now();
        prove(&ch, sh.as_ref(), &cl, &req).map_err(|u| (u, t.elapsed()))
    })
    .await;
    match res {
        Ok(Ok(target)) => Ok(target),
        Ok(Err((u, elapsed))) => {
            if !matches!(u.refusal, Refusal::ProofPending | Refusal::Unavailable) {
                log_refusal(s.channel, u.refusal.code(), u.waited.max(elapsed), u.reason);
            }
            Err(u.refusal)
        }
        Err(e) => Err(crate::unavailable(e)),
    }
}
pub(super) fn log_refusal(ch: &Channel, code: &str, waited: Duration, reason: &str) {
    let unsent = matches!(code, "CHECKLIST_UNAVAILABLE" | "HOST_UNAVAILABLE");
    let what = if unsent { "call" } else { "conversation proof" };
    let (provider, container, ms) = (ch.provider, &ch.container.name, waited.as_millis());
    log(format_args!(
        "{what} refused code={code} provider={provider:?} container={container} waited_ms={ms} reason={reason}"
    ));
}
fn prove(
    ch: &Channel,
    shared: Option<&crate::conversation::codex_workspace::SharedHost>,
    claude: &ClaudeCalls,
    request: &Value,
) -> Result<ConversationTarget, Unproven> {
    if let Some(shared) = shared {
        let thread = required_thread(request)?;
        shared.check(thread)?;
        return Ok(ConversationTarget::root(thread));
    }
    let process = Process::new(&ch.proc, ch.parent.0);
    match ch.provider {
        ProviderKind::Claude => claude.prove(&process, request),
        ProviderKind::Codex => codex(&process, request).map(ConversationTarget::root),
        ProviderKind::Gemini => Ok(conversation::gemini::prove(&process, request)?),
    }
}
const PATIENCE: Patience = Patience {
    pinned: Duration::from_secs(8),
    refused: Duration::from_secs(45),
};
const AT_ONCE: Patience = Patience {
    pinned: Duration::MAX,
    refused: Duration::ZERO,
};
const MAX_SEARCHES: usize = 256;
const FORGOTTEN: Duration = ATTACHMENT_BUDGET;

#[derive(Default)]
struct ClaudeState {
    pinned: Option<Uuid>,
    searches: BTreeMap<String, ClaudeSearch>,
}
pub(super) struct ClaudeCalls {
    pub(super) patience: Patience,
    state: Mutex<ClaudeState>,
}
impl Default for ClaudeCalls {
    fn default() -> Self {
        Self {
            patience: PATIENCE,
            state: Mutex::default(),
        }
    }
}
impl ClaudeCalls {
    pub(super) fn wait_for(&self, request: &Value) -> bool {
        let lock = || self.state.lock().unwrap_or_else(PoisonError::into_inner);
        tool_use(request).is_some_and(|id| lock().searches.contains_key(id))
    }
    fn prove(&self, process: &Process, request: &Value) -> Result<ConversationTarget, Unproven> {
        let id = tool_use(request)
            .ok_or_else(|| Unproven::missing("the call carries no valid tool_use ID"))?;
        let dir = contained::open_dir(&process.root(), &transcripts(process)?)
            .map_err(|_| Unproven::missing("this working directory has no transcript folder"))?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let pinned = state.pinned;
        state.searches.retain(|_, s| s.waited() < FORGOTTEN);
        let room = state.searches.len() < MAX_SEARCHES || state.searches.contains_key(id);
        let mut single = ClaudeSearch::default();
        let (search, patience) = if room {
            (
                state.searches.entry(id.to_owned()).or_default(),
                self.patience,
            )
        } else {
            (&mut single, AT_ONCE)
        };
        let found = search.look((&contained::descriptor_path(&dir), id), pinned, patience);
        if found == Err(Refusal::ProofPending) {
            return Err(Refusal::ProofPending.into());
        }
        let waited = search.waited();
        state.searches.remove(id);
        self.finish(&mut state, found, waited)
    }
    fn finish(
        &self,
        state: &mut ClaudeState,
        found: Result<ConversationTarget, Refusal>,
        waited: Duration,
    ) -> Result<ConversationTarget, Unproven> {
        let target = found.map_err(|refusal| Unproven {
            refusal,
            reason: refusal.unproved(),
            waited,
        })?;
        if target.subagent.is_none() {
            state.pinned = Some(target.conversation);
        }
        if waited >= self.patience.pinned {
            log(format_args!(
                "conversation proof came late waited_ms={}",
                waited.as_millis()
            ));
        }
        Ok(target)
    }
}
fn tool_use(request: &Value) -> Option<&str> {
    let id = request["params"]["_meta"]["claudecode/toolUseId"].as_str()?;
    checklist_cli_container_relay::claude_transcripts::valid_tool_use_id(id).then_some(id)
}
fn transcripts(process: &Process) -> Result<String, Refusal> {
    let config = match process.environment("CLAUDE_CONFIG_DIR")? {
        Some(dir) => dir,
        None => format!("{}/.claude", conversation::process_home(process)?),
    };
    let slug = conversation::claude_slug(&process.cwd()?);
    Ok(format!("{}/projects/{slug}", config.trim_end_matches('/')))
}
fn codex(process: &Process, request: &Value) -> Result<Uuid, Unproven> {
    if process.codex_shared_parent()? {
        return Err(Refusal::UnknownProcess.into());
    }
    let thread = request_thread(request, Refusal::NoSessionId)?;
    let home = conversation::codex_workspace::codex_home(process)?;
    let open = process.descriptor_targets()?;
    conversation::codex_rollout(&open, &home, thread).map_err(|r| match r {
        Refusal::NoSessionId if thread.is_some() => {
            Unproven::missing("Codex does not hold the rollout of the named thread open")
        }
        Refusal::NoSessionId => Unproven::missing("Codex holds no rollout open"),
        r => r.into(),
    })
}
pub(super) fn required_thread(request: &Value) -> Result<Uuid, Refusal> {
    request_thread(request, Refusal::CodexThreadRequired)?.ok_or(Refusal::CodexThreadRequired)
}
fn request_thread(request: &Value, refusal: Refusal) -> Result<Option<Uuid>, Refusal> {
    host_thread_value(request).map_err(|_| refusal)
}
pub(super) fn register_live(
    ch: &super::Channel,
    registry: &checklist_cli_container_relay::Registry,
    workspace_path: &str,
    session: &checklist_client::commands::mcp::channel::SharedEnrollment,
) -> Option<checklist_cli_container_relay::Registration> {
    use checklist_cli_container_relay::{Provider, Serving};
    use checklist_cli_native_proof::desktop::NativeRecipient;
    if ch.read_only {
        return None;
    }
    let provider = match ch.provider {
        ProviderKind::Claude => Provider::Claude,
        ProviderKind::Codex => Provider::Codex,
        ProviderKind::Gemini => Provider::Gemini,
    };
    let r = NativeRecipient::enrolled(&session.enrolled)?;
    let serving = Serving {
        shim_pid: ch.shim.0,
        provider_pid: ch.parent.0,
        provider_start: ch.parent.1.start,
        container_id: ch.container.id.clone(),
        t3_container: ch.t3_container,
        provider,
        generation: r.generation,
    };
    let live = Some((workspace_path.to_owned(), session.live_session()));
    Some(registry.register_with_live(r.session, serving, live))
}
