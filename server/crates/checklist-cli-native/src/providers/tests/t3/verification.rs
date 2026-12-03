use super::{LaunchFence, NullableId, Runtime, check_version, process, url_segment};
use checklist_client::commands::{BrokerBinding, Digest};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Show {
    thread: Thread,
    #[serde(rename = "messages")]
    _messages: [Value; 0],
    #[serde(rename = "error")]
    _error: NullableId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    thread_id: String,
    project_id: String,
    provider_instance_id: String,
    model: String,
    #[serde(rename = "status")]
    _status: ThreadStatus,
    active_run_id: NullableId,
    link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ThreadStatus {
    Idle,
    Preparing,
    Queued,
    Starting,
    Running,
    Waiting,
    Completed,
    Interrupted,
    Failed,
    Cancelled,
    RolledBack,
}

pub(crate) struct VerifiedThread {
    pub(crate) thread_id: String,
    pub(crate) link: Option<String>,
}

pub(super) async fn show(runtime: &Runtime, thread_id: &str) -> Option<VerifiedThread> {
    if !url_segment(thread_id) || thread_id.starts_with('-') {
        return None;
    }
    let mut command = runtime.thread_command("show");
    command.args(["--messages", "0", thread_id]);
    let output = process::run(command, None, None, || true).await.ok()?;
    show_result(&output, runtime, thread_id)
}

pub(super) fn show_result(
    output: &[u8],
    runtime: &Runtime,
    thread_id: &str,
) -> Option<VerifiedThread> {
    let thread = serde_json::from_slice::<Show>(output).ok()?.thread;
    let binding = &runtime.binding;
    let link = format!(
        "{}/threads/{}/{}",
        runtime.approved_origin, binding.environment_id, thread_id,
    );
    if thread.thread_id != thread_id
        || thread.project_id != binding.t3_project_id
        || thread.provider_instance_id != binding.provider_instance_id
        || thread.model != binding.model
        || !thread.active_run_id.valid()
    {
        return None;
    }
    // The pin often emits its own Markdown deep link. The verified runtime
    // and returned IDs establish the browser target. Keep only an exact
    // approved HTTPS hint and leave all other native link text private.
    Some(VerifiedThread {
        thread_id: thread.thread_id,
        link: thread.link.filter(|value| *value == link),
    })
}

/// The supervisor must obtain this correlation from a protected source that
/// observes both native launch identities. No T3 CLI read supplies it.
pub(crate) struct BackingConversation {
    pub(crate) binding_digest: Digest,
    pub(crate) thread_id: String,
    pub(crate) broker_binding_digest: Digest,
}

/// Cross-check the protected correlation against the exact independently
/// verified 6A broker session and the pinned T3 environment. The caller in
/// the broker still enforces its existing per-request peer and cgroup proof.
pub(crate) async fn verify_backing(
    fence: &dyn LaunchFence,
    peer: &BrokerBinding,
    attribution: &BackingConversation,
) -> Option<VerifiedThread> {
    let runtime = fence.current().filter(|runtime| runtime.valid())?;
    if !backing_matches(runtime, peer, attribution)
        || check_version(runtime).await.is_err()
        || fence.current() != Some(runtime)
    {
        return None;
    }
    let observed = show(runtime, &attribution.thread_id).await?;
    (fence.current() == Some(runtime)).then_some(observed)
}

fn backing_matches(runtime: &Runtime, peer: &BrokerBinding, source: &BackingConversation) -> bool {
    let binding = &runtime.binding;
    let scope = match binding.provider.as_str() {
        "claude" => "claude_cli",
        "codex" => "codex_cli",
        _ => return false,
    };
    peer.validate().is_ok()
        && peer.provider == binding.provider
        && peer.binding_scope == scope
        && peer.subagent.is_none()
        && peer.parent_session.is_none()
        && peer.root_fingerprint == binding.workspace_identity
        && Digest::canonical(peer).is_ok_and(|digest| digest == source.broker_binding_digest)
        && Digest::canonical(binding).is_ok_and(|digest| digest == source.binding_digest)
}

/// The pinned CLI provides no atomic pending-item admission or complete view
/// of items queued outside Checklist. There is no native send branch.
pub(crate) const RELAY_UNAVAILABLE: &str = "pending_queue_unverified";
