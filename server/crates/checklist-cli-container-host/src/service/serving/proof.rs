//! Conversation-proof helpers for non-shared Claude and Codex container channels.

use crate::{Refusal, contained, conversation, procfs::Process};
use checklist_cli_container_relay::ConversationTarget;
use checklist_client::commands::mcp::host_thread;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

pub(super) const SETTLE: Duration = Duration::from_secs(8);

/// The Claude session whose transcript holds this call's `tool_use` ID.
pub(super) fn claude(
    process: &Process,
    request: &Value,
    pinned: Option<Uuid>,
) -> Result<ConversationTarget, Refusal> {
    let tool_use = request["params"]["_meta"]["claudecode/toolUseId"]
        .as_str()
        .ok_or(Refusal::NoSessionId)?;
    let config = match process.environment("CLAUDE_CONFIG_DIR")? {
        Some(dir) => dir,
        None => format!("{}/.claude", conversation::process_home(process)?),
    };
    let slug = conversation::claude_slug(&process.cwd()?);
    let projects = format!("{}/projects/{slug}", config.trim_end_matches('/'));
    let dir = contained::open_dir(&process.root(), &projects).map_err(|_| Refusal::NoSessionId)?;
    conversation::claude_session_settled(
        &contained::descriptor_path(&dir),
        tool_use,
        SETTLE,
        pinned,
    )
}

/// The Codex thread whose rollout file the provider holds open.
pub(super) fn codex(process: &Process, request: &Value) -> Result<Uuid, Refusal> {
    if process.codex_shared_parent()? {
        return Err(Refusal::UnknownProcess);
    }
    let thread = request_thread(request, Refusal::NoSessionId)?;
    let codex_home = conversation::codex_workspace::codex_home(process)?;
    conversation::codex_rollout(&process.descriptor_targets()?, &codex_home, thread)
}

fn request_thread(request: &Value, refusal: Refusal) -> Result<Option<Uuid>, Refusal> {
    let bytes = serde_json::to_vec(request).map_err(|_| refusal)?;
    host_thread(&bytes).map_err(|_| refusal)
}

pub(super) fn required_thread(request: &Value) -> Result<Uuid, Refusal> {
    request_thread(request, Refusal::CodexThreadRequired)?.ok_or(Refusal::CodexThreadRequired)
}

pub(super) fn register_live(
    ch: &super::Channel,
    registry: &checklist_cli_container_relay::Registry,
    session: &checklist_client::commands::mcp::channel::SharedEnrollment,
) -> Option<checklist_cli_container_relay::Registration> {
    use crate::admission::ProviderKind;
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
