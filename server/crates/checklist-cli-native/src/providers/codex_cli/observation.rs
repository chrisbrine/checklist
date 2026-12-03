use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

const CODEX_VERSION: &str = "0.166.0-alpha.5.1";

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Capture {
    ClaudeStream {
        launch_id: Uuid,
        event: Value,
    },
    CodexAppServer {
        version: String,
        request_id: u64,
        thread_id: Uuid,
        rollout_home: PathBuf,
        reply: Value,
    },
}

pub(super) struct ObservedRoot {
    pub(super) conversation: Uuid,
    pub(super) workspace: PathBuf,
}

impl Capture {
    #[cfg(target_os = "linux")]
    pub(super) fn profile(&self) -> Option<&Path> {
        match self {
            Self::ClaudeStream { .. } => None,
            Self::CodexAppServer { rollout_home, .. } => Some(rollout_home),
        }
    }

    pub(super) fn provider(&self) -> (&'static str, &'static str) {
        match self {
            Self::ClaudeStream { .. } => ("claude", "claude_cli"),
            Self::CodexAppServer { .. } => ("codex", "codex_cli"),
        }
    }

    pub(super) fn root(self) -> io::Result<ObservedRoot> {
        match self {
            Self::ClaudeStream { launch_id, event } => super::claude_cli::root(event, launch_id),
            Self::CodexAppServer {
                version,
                request_id,
                thread_id,
                rollout_home,
                reply,
            } => codex_root(&version, request_id, thread_id, &rollout_home, reply),
        }
    }
}

#[derive(Deserialize)]
struct CodexReply {
    id: u64,
    result: CodexResult,
}

#[derive(Deserialize)]
struct CodexResult {
    thread: CodexThread,
}

#[derive(Deserialize)]
struct CodexThread {
    id: String,
    cwd: PathBuf,
    path: PathBuf,
}

fn codex_root(
    version: &str,
    request_id: u64,
    thread_id: Uuid,
    rollout_home: &Path,
    reply: Value,
) -> io::Result<ObservedRoot> {
    let reply: CodexReply = serde_json::from_value(reply).map_err(|_| proof_refused())?;
    let thread = reply.result.thread;
    let conversation = canonical_id(&thread.id)?;
    let relative = thread
        .path
        .strip_prefix(rollout_home.join("sessions"))
        .map_err(|_| proof_refused())?;
    let name = relative
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(proof_refused)?;
    if version != CODEX_VERSION
        || reply.id != request_id
        || conversation != thread_id
        || !rollout_home.is_absolute()
        || !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        || !name.starts_with("rollout-")
        || !name.ends_with(&format!("-{conversation}.jsonl"))
    {
        return Err(proof_refused());
    }
    Ok(ObservedRoot {
        conversation,
        workspace: thread.cwd,
    })
}

pub(super) fn canonical_id(value: &str) -> io::Result<Uuid> {
    let id = Uuid::parse_str(value).map_err(|_| proof_refused())?;
    if id.is_nil() || id.hyphenated().to_string() != value {
        return Err(proof_refused());
    }
    Ok(id)
}

pub(super) fn proof_refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "unverified provider binding",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_requires_the_exact_launch_init() {
        let launch = Uuid::new_v4();
        let event = json!({
            "type":"system", "subtype":"init", "session_id":launch,
            "claude_code_version":"2.1.304", "cwd":"/fixture/root"
        });
        let capture = |event| Capture::ClaudeStream {
            launch_id: launch,
            event,
        };
        let observed = capture(event.clone());
        assert_eq!(observed.provider(), ("claude", "claude_cli"));
        let observed = observed.root().unwrap();
        assert_eq!(observed.conversation, launch);
        assert_eq!(observed.workspace, Path::new("/fixture/root"));
        for (key, value) in [
            ("session_id", json!(Uuid::new_v4())),
            ("session_id", json!(launch.simple().to_string())),
            ("claude_code_version", json!("2.1.305")),
            ("subtype", json!("hook_response")),
        ] {
            let mut changed = event.clone();
            changed[key] = value;
            assert!(capture(changed).root().is_err());
        }
    }

    #[test]
    fn codex_requires_the_exact_app_server_reply_and_rollout() {
        let thread = Uuid::new_v4();
        let capture = |id, path, version: &str| Capture::CodexAppServer {
            request_id: 4,
            version: version.to_owned(),
            thread_id: thread,
            rollout_home: "/fixture/profile".into(),
            reply: json!({"id":id,"result":{"thread":{"id":thread,"cwd":"/fixture/root","path":path}}}),
        };
        let path = format!("/fixture/profile/sessions/2026/12/02/rollout-date-{thread}.jsonl");
        let observed = capture(4, path.clone(), CODEX_VERSION);
        assert_eq!(observed.provider(), ("codex", "codex_cli"));
        assert_eq!(observed.root().unwrap().conversation, thread);
        assert!(capture(5, path.clone(), CODEX_VERSION).root().is_err());
        assert!(capture(4, path, "0.166.0").root().is_err());
        for path in [
            format!("/fixture/profile/sessions/../../rollout-date-{thread}.jsonl"),
            format!("/fixture/profile/archive/rollout-date-{thread}.jsonl"),
            format!(
                "/fixture/profile/sessions/rollout-date-{}.jsonl",
                Uuid::new_v4()
            ),
        ] {
            assert!(capture(4, path, CODEX_VERSION).root().is_err());
        }
        #[cfg(all(target_os = "linux", debug_assertions))]
        assert_desktop_observation(thread);
    }

    #[cfg(all(target_os = "linux", debug_assertions))]
    fn assert_desktop_observation(thread: Uuid) {
        use crate::desktop_providers::policy::{
            OPEN_COOLDOWN_SECONDS, Refusal, freshness, observed_item,
        };
        let notice = format!("Queued message fixture-item for thread {thread}.\n");
        assert_eq!(
            observed_item(notice.as_bytes(), thread),
            Some("fixture-item")
        );
        assert_eq!(observed_item(notice.as_bytes(), Uuid::new_v4()), None);
        assert_eq!(OPEN_COOLDOWN_SECONDS, 300);
        assert_eq!(freshness(900, 900, 1000, true), Ok(()));
        assert_eq!(
            freshness(899, 900, 1000, true),
            Err(Refusal::PredatesActivation)
        );
    }

    #[test]
    #[ignore = "requires the disposable pinned provider capture"]
    fn native_cli_provider_captures() {
        let fixture = std::env::var_os("CHECKLIST_6A_CAPTURE_FIXTURE").expect("capture fixture");
        let records = std::fs::read_to_string(fixture).expect("synthetic provider launch captures");
        let mut providers = std::collections::BTreeSet::new();
        for line in records.lines() {
            let capture: Capture = serde_json::from_str(line).expect("native event envelope");
            let (provider, _) = capture.provider();
            let observed = capture.root().expect("verify the pinned native event");
            assert!(observed.workspace.is_absolute());
            assert!(providers.insert(provider));
        }
        assert_eq!(providers, ["claude", "codex"].into());
    }
}
