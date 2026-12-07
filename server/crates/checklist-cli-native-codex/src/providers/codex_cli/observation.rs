use checklist_cli_native_claude::cli as claude_cli;
use checklist_cli_native_proof::cli::{ObservedRoot, canonical_id, proof_refused};
use serde::Deserialize;
use serde_json::Value;
use std::{io, path::PathBuf};
use uuid::Uuid;

#[path = "observation/codex.rs"]
mod codex;

#[cfg(test)]
use codex::CODEX_VERSION;

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum Capture {
    ClaudeStream {
        launch_id: Uuid,
        event: Value,
    },
    CodexAppServerRequest {
        version: String,
        rollout_home: PathBuf,
        request: Value,
        reply: Value,
    },
    CodexExec {
        version: String,
        rollout_home: PathBuf,
        workspace: PathBuf,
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

impl Capture {
    #[cfg(target_os = "linux")]
    pub fn profile(&self) -> Option<&std::path::Path> {
        match self {
            Self::ClaudeStream { .. } => None,
            Self::CodexAppServer { rollout_home, .. }
            | Self::CodexAppServerRequest { rollout_home, .. }
            | Self::CodexExec { rollout_home, .. } => Some(rollout_home),
        }
    }

    pub fn provider(&self) -> (&'static str, &'static str) {
        match self {
            Self::ClaudeStream { .. } => ("claude", "claude_cli"),
            Self::CodexAppServer { .. }
            | Self::CodexAppServerRequest { .. }
            | Self::CodexExec { .. } => ("codex", "codex_cli"),
        }
    }

    pub fn root(self) -> io::Result<ObservedRoot> {
        match self {
            Self::ClaudeStream { launch_id, event } => claude_cli::root(event, launch_id),
            Self::CodexAppServerRequest {
                version,
                rollout_home,
                request,
                reply,
            } => codex::requested_root(&version, &rollout_home, request, reply),
            Self::CodexExec {
                version,
                rollout_home,
                workspace,
                event,
            } => codex::exec_root(&version, &rollout_home, workspace, event),
            Self::CodexAppServer {
                version,
                request_id,
                thread_id,
                rollout_home,
                reply,
            } => codex::root(&version, request_id, thread_id, &rollout_home, reply),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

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
        for version in ["2.1.304", "2.1.334"] {
            let mut current = event.clone();
            current["claude_code_version"] = json!(version);
            let observed = capture(current);
            assert_eq!(observed.provider(), ("claude", "claude_cli"));
            let observed = observed.root().unwrap();
            assert_eq!(observed.conversation, launch);
            assert_eq!(observed.workspace, Path::new("/fixture/root"));
        }
        for (key, value) in [
            ("session_id", json!(Uuid::new_v4())),
            ("session_id", json!(launch.simple().to_string())),
            ("claude_code_version", json!("2.1.305")),
            ("claude_code_version", json!("2.1.333")),
            ("claude_code_version", json!("2.1.335")),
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
