//! T3 machine-host adapter. The supervisor owns the runtime fence and the
//! existing broker owns the provider channel and credentials.

mod process;
#[cfg(target_os = "linux")]
pub mod supervisor;

use checklist_client::commands::{BrokerBinding, Digest, Error, Machine, validate_origin};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
use uuid::Uuid;

const PIN: &str = "t3 v0.1.14-nightly.20261201.5580";
const PROMPT_LIMIT: usize = 16 * 1024;
const MAX_LAUNCH_WINDOW_MS: u64 = 30_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub machine_id: String,
    pub t3_project_id: String,
    pub environment_id: String,
    pub workspace_identity: Digest,
    pub provider: String,
    pub provider_instance_id: String,
    pub model: String,
}

impl Binding {
    fn valid(&self) -> bool {
        identifier(&self.machine_id)
            && url_segment(&self.environment_id)
            && matches!(self.provider.as_str(), "claude" | "codex")
            && [&self.t3_project_id, &self.provider_instance_id, &self.model]
                .into_iter()
                .all(|value| identifier(value) && value == value.trim() && !value.starts_with('-'))
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub binding: Binding,
    pub program: PathBuf,
    pub base_dir: PathBuf,
    pub workspace: PathBuf,
    pub approved_origin: String,
}

impl Runtime {
    fn valid(&self) -> bool {
        self.binding.valid()
            && self.program.is_absolute()
            && self.base_dir.is_absolute()
            && self.workspace.is_absolute()
            && validate_origin(&self.approved_origin).is_ok()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.env_clear().current_dir(&self.workspace).args(args);
        command
    }

    fn thread_command(&self, action: &str) -> Command {
        let mut command = self.command(&["thread", action, "--json", "--base-dir"]);
        command.arg(&self.base_dir);
        command
    }
}

/// A trusted host owns this guard only while it can hold the actual
/// T3 runtime, project-to-workspace and provider configuration fixed.
/// A CLI status read, a metadata file or a user-provided promise cannot
/// construct the guard. A missing or invalidated fence must return None.
pub trait LaunchFence {
    fn current(&self) -> Option<&Runtime>;
}

#[derive(Deserialize)]
struct Job {
    kind: String,
    project_id: String,
    task_id: String,
    expected_revision: String,
    binding: Binding,
    binding_digest: Digest,
    #[serde(flatten)]
    lease: Lease,
}

#[derive(Deserialize, Serialize)]
struct Lease {
    operation_id: Uuid,
    job_id: Uuid,
    lease_owner: Uuid,
    lease_epoch: String,
    machine_generation: String,
}

impl Job {
    fn valid(&self) -> bool {
        self.kind == "t3_thread_start"
            && identifier(&self.project_id)
            && identifier(&self.task_id)
            && revision(&self.expected_revision)
            && revision(&self.lease.lease_epoch)
            && revision(&self.lease.machine_generation)
            && !self.lease.operation_id.is_nil()
            && !self.lease.job_id.is_nil()
            && !self.lease.lease_owner.is_nil()
            && self.binding.valid()
            && Digest::canonical(&self.binding).is_ok_and(|digest| digest == self.binding_digest)
    }

    fn request(&self, kind: &str) -> Value {
        json!({
            "kind":kind,
            "lease":self.lease,
            "binding_digest":self.binding_digest
        })
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Outcome {
    Started {
        thread_id: String,
        t3_project_id: String,
    },
    Refused {
        reason: &'static str,
    },
    Unavailable {
        reason: &'static str,
    },
    Unknown {
        reason: &'static str,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Jobs {
    jobs: Vec<Job>,
}

/// Handle at most one job on a real machine request. A lost authorization
/// reply never reaches the CLI and a lost result never reissues the job here.
pub async fn start_once(machine: &Machine, fence: Option<&dyn LaunchFence>) -> Result<(), Error> {
    let mut reply = machine.lease(json!({"kind":"t3_thread_start"})).await?;
    let jobs: Jobs = serde_json::from_value(take_data(&mut reply)?)
        .map_err(|_| Error::Protocol("invalid T3 job lease"))?;
    let job = match jobs.jobs.as_slice() {
        [] => return Ok(()),
        [job] if job.valid() => job,
        _ => return Err(Error::Protocol("invalid T3 job lease")),
    };
    start_job(job, fence, async |request| {
        machine.observations(request).await
    })
    .await
}

async fn start_job(
    job: &Job,
    fence: Option<&dyn LaunchFence>,
    observe: impl AsyncFn(Value) -> Result<Value, Error>,
) -> Result<(), Error> {
    let outcome = start(job, fence, || async {
        launch_permission(observe(job.request("t3_thread_start_authorize")).await?)
    })
    .await?;
    let Some(outcome) = outcome else {
        return Ok(());
    };
    let mut result = job.request("t3_thread_start_result");
    result["outcome"] = json!(outcome);
    report_observation(&observe, result).await?;
    if let Outcome::Started { thread_id, .. } = outcome
        && let Ok(runtime) = fresh_runtime(job, fence, None)
        && check_version(runtime).await.is_ok()
        && fresh_runtime(job, fence, Some(runtime)).is_ok()
        && let Some(thread) = show(runtime, &thread_id).await
        && fresh_runtime(job, fence, Some(runtime)).is_ok()
    {
        let mut request = job.request("t3_thread_verified");
        request["thread_id"] = json!(thread.thread_id);
        request["t3_project_id"] = json!(runtime.binding.t3_project_id);
        request["environment_id"] = json!(runtime.binding.environment_id);
        request["provider_instance_id"] = json!(runtime.binding.provider_instance_id);
        request["model"] = json!(runtime.binding.model);
        if let Some(link) = &thread.link {
            request["link"] = json!(link);
        }
        report_observation(&observe, request).await?;
    }
    Ok(())
}

#[derive(Debug)]
struct LaunchPermission {
    prompt: String,
    window: Duration,
}

fn launch_permission(mut reply: Value) -> Result<Option<LaunchPermission>, Error> {
    if reply.get("error").is_some() {
        return Ok(None);
    }
    let invalid = Error::Protocol("invalid T3 launch permission");
    let Value::Object(mut data) = take_data(&mut reply)? else {
        return Err(invalid);
    };
    if data.get("state").and_then(Value::as_str) == Some("refused") && !data.contains_key("prompt")
    {
        return Ok(None);
    }
    if data.len() == 2
        && let Some(Value::String(prompt)) = data.remove("prompt")
        && !prompt.trim().is_empty()
        && prompt.len() <= PROMPT_LIMIT
        && let Some(ms) = data.get("launch_within_ms").and_then(Value::as_u64)
        && (1..=MAX_LAUNCH_WINDOW_MS).contains(&ms)
    {
        return Ok(Some(LaunchPermission {
            prompt,
            window: Duration::from_millis(ms),
        }));
    }
    Err(invalid)
}

async fn report_observation(
    observe: &impl AsyncFn(Value) -> Result<Value, Error>,
    request: Value,
) -> Result<(), Error> {
    // Only observations of an already determined outcome are replayable.
    // The original lease, binding and evidence are kept for one exact replay.
    let mut reply = match observe(request.clone()).await {
        Err(Error::Network | Error::Protocol(_)) => observe(request).await?,
        result => result?,
    };
    take_data(&mut reply)?;
    Ok(())
}

fn take_data(reply: &mut Value) -> Result<Value, Error> {
    if reply.get("error").is_some() {
        return Err(Error::Protocol("T3 host request refused"));
    }
    reply
        .get_mut("data")
        .map(Value::take)
        .ok_or(Error::Protocol(
            "T3 host request refused or response invalid",
        ))
}

async fn start(
    job: &Job,
    fence: Option<&dyn LaunchFence>,
    authorize: impl AsyncFnOnce() -> Result<Option<LaunchPermission>, Error>,
) -> Result<Option<Outcome>, Error> {
    let runtime = match fresh_runtime(job, fence, None) {
        Ok(runtime) => runtime,
        Err(outcome) => return Ok(Some(outcome)),
    };
    if let Err(outcome) = check_version(runtime).await {
        return Ok(Some(outcome));
    }
    if let Err(outcome) = fresh_runtime(job, fence, Some(runtime)) {
        return Ok(Some(outcome));
    }
    // Count the entire RPC so delayed replies cannot extend the server's window.
    let authorization_started = Instant::now();
    let Some(permission) = authorize().await? else {
        return Ok(None);
    };
    if let Err(outcome) = fresh_runtime(job, fence, Some(runtime)) {
        return Ok(Some(outcome));
    }
    let binding = &runtime.binding;
    let mut command = runtime.thread_command("start");
    command.args([
        "--provider",
        &binding.provider_instance_id,
        "--model",
        &binding.model,
        &binding.t3_project_id,
        "-",
    ]);
    let deadline = authorization_started + permission.window;
    let still_fenced = || fresh_runtime(job, fence, Some(runtime)).is_ok();
    let outcome = match process::run(
        command,
        Some(&permission.prompt),
        Some(deadline),
        still_fenced,
    )
    .await
    {
        Ok(output) => start_result(&output, binding),
        Err(process::Failure::NotSpawned) => Outcome::Unavailable {
            reason: "launch_unavailable",
        },
        Err(process::Failure::PermitExpired) => Outcome::Refused {
            reason: "launch_fence_unavailable",
        },
        Err(process::Failure::Incomplete) => Outcome::Unknown {
            reason: "launch_outcome_unknown",
        },
    };
    Ok(Some(outcome))
}

fn fresh_runtime<'a>(
    job: &Job,
    fence: Option<&'a dyn LaunchFence>,
    previous: Option<&Runtime>,
) -> Result<&'a Runtime, Outcome> {
    let runtime = fence
        .and_then(LaunchFence::current)
        .filter(|runtime| runtime.valid())
        .ok_or(Outcome::Unavailable {
            reason: "launch_fence_unavailable",
        })?;
    if runtime.binding != job.binding || previous.is_some_and(|previous| previous != runtime) {
        return Err(Outcome::Refused {
            reason: "target_changed",
        });
    }
    Ok(runtime)
}

async fn check_version(runtime: &Runtime) -> Result<(), Outcome> {
    let version = process::run(runtime.command(&["--version"]), None, None, || true)
        .await
        .map_err(|_| Outcome::Unavailable {
            reason: "cli_unavailable",
        })?;
    if version.strip_suffix(b"\n").unwrap_or(&version) != PIN.as_bytes() {
        return Err(Outcome::Unavailable {
            reason: "cli_version_unsupported",
        });
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NullableId {
    Id(String),
    Null,
}

impl NullableId {
    fn valid(&self) -> bool {
        match self {
            Self::Id(id) => identifier(id),
            Self::Null => true,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Started {
    thread_id: String,
    project_id: String,
    run_id: NullableId,
}

fn start_result(output: &[u8], binding: &Binding) -> Outcome {
    if let Ok(result) = serde_json::from_slice::<Started>(output)
        && result.project_id == binding.t3_project_id
        && url_segment(&result.thread_id)
        && !result.thread_id.starts_with('-')
        && result.run_id.valid()
    {
        Outcome::Started {
            thread_id: result.thread_id,
            t3_project_id: result.project_id,
        }
    } else {
        Outcome::Unknown {
            reason: "launch_result_invalid",
        }
    }
}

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

pub struct VerifiedThread {
    pub thread_id: String,
    pub link: Option<String>,
}

async fn show(runtime: &Runtime, thread_id: &str) -> Option<VerifiedThread> {
    if !url_segment(thread_id) || thread_id.starts_with('-') {
        return None;
    }
    let mut command = runtime.thread_command("show");
    command.args(["--messages", "0", thread_id]);
    let output = process::run(command, None, None, || true).await.ok()?;
    show_result(&output, runtime, thread_id)
}

fn show_result(output: &[u8], runtime: &Runtime, thread_id: &str) -> Option<VerifiedThread> {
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
pub struct BackingConversation {
    pub binding_digest: Digest,
    pub thread_id: String,
    pub broker_binding_digest: Digest,
}

/// Cross-check the protected correlation against the exact independently
/// verified 6A broker session and the pinned T3 environment. The caller in
/// the broker still enforces its existing per-request peer and cgroup proof.
pub async fn verify_backing(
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
pub const RELAY_UNAVAILABLE: &str = "pending_queue_unverified";

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn url_segment(value: &str) -> bool {
    (1..=200).contains(&value.len())
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

fn revision(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<i64>().is_ok_and(|number| number > 0)
}

#[cfg(test)]
mod tests;
