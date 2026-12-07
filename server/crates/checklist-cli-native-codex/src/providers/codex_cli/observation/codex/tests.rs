use super::*;
use serde_json::json;

const THREAD: &str = "89121f8f-0263-4371-934c-2c5b38610436";
const HOME: &str = "/fixture/profile";
const CURRENT_APP_SERVER: &str = "0.173.0";

fn reply() -> Value {
    json!({"id":4,"result":{"thread":{
        "id":THREAD,"cwd":"/fixture/root",
        "path":format!("{HOME}/sessions/2026/12/03/rollout-date-{THREAD}.jsonl")
    }}})
}

fn request(method: &str) -> Value {
    let mut request = json!({"id":4,"method":method,"params":{"cwd":"/fixture/root"}});
    if method == "thread/resume" {
        request["params"]["threadId"] = json!(THREAD);
    }
    request
}

fn rejected(request: Value, reply: Value) -> bool {
    [CODEX_VERSION, CURRENT_APP_SERVER]
        .into_iter()
        .all(|version| {
            requested_root(version, Path::new(HOME), request.clone(), reply.clone()).is_err()
        })
}

#[test]
fn protected_start_and_resume_match_request_and_response() {
    for method in ["thread/start", "thread/resume"] {
        for version in [CODEX_VERSION, CURRENT_APP_SERVER] {
            let observed =
                requested_root(version, Path::new(HOME), request(method), reply()).unwrap();
            assert_eq!(observed.conversation.to_string(), THREAD);
            assert_eq!(observed.workspace, Path::new("/fixture/root"));
        }
    }
    for method in ["turn/start", "thread/read", "thread/fork"] {
        assert!(rejected(request(method), reply()));
    }
    let mut unexpected_target = request("thread/start");
    unexpected_target["params"]["threadId"] = json!(THREAD);
    assert!(rejected(unexpected_target, reply()));
}

#[test]
fn current_app_server_accepts_only_explicitly_persistent_start_option() {
    let capture = |version, method, ephemeral| {
        let mut start = request(method);
        start["params"]["ephemeral"] = ephemeral;
        requested_root(version, Path::new(HOME), start, reply())
    };
    assert!(capture(CURRENT_APP_SERVER, "thread/start", json!(false)).is_ok());
    for ephemeral in [json!(true), json!(null), json!("false")] {
        assert!(capture(CURRENT_APP_SERVER, "thread/start", ephemeral).is_err());
    }
    assert!(capture(CURRENT_APP_SERVER, "thread/resume", json!(false)).is_err());
    assert!(capture(CODEX_VERSION, "thread/start", json!(false)).is_err());
}

#[test]
fn protected_request_rejects_wrong_target_id_workspace_and_missing_target() {
    for (field, value) in [
        ("threadId", json!(Uuid::new_v4())),
        ("threadId", json!("invalid")),
        ("threadId", Value::Null),
        ("cwd", json!("/different/root")),
    ] {
        let mut changed = request("thread/resume");
        changed["params"][field] = value;
        assert!(rejected(changed, reply()));
    }
    let mut changed = request("thread/start");
    changed["id"] = json!(5);
    assert!(rejected(changed, reply()));
    for field in ["path", "history", "thread_id"] {
        let mut changed = request("thread/resume");
        changed["params"][field] = json!("unbound target");
        assert!(rejected(changed, reply()));
    }
    let mut changed = reply();
    changed["error"] = json!({"message":"failed"});
    assert!(rejected(request("thread/start"), changed));
}

#[test]
fn protected_reply_rejects_noncanonical_identity_and_paths() {
    for (field, value) in [
        ("id", json!(Uuid::nil())),
        ("id", json!(THREAD.replace('-', ""))),
        ("cwd", json!("relative/root")),
        ("cwd", json!("/fixture/../root")),
        (
            "path",
            json!(format!("{HOME}/sessions/../rollout-date-{THREAD}.jsonl")),
        ),
        (
            "path",
            json!(format!("/other/sessions/rollout-date-{THREAD}.jsonl")),
        ),
        (
            "path",
            json!(format!(
                "{HOME}/sessions/rollout-date-{}.jsonl",
                Uuid::new_v4()
            )),
        ),
    ] {
        let mut changed = reply();
        changed["result"]["thread"][field] = value;
        assert!(rejected(request("thread/start"), changed));
    }
    for home in ["relative", "/fixture/../profile"] {
        for version in [CODEX_VERSION, CURRENT_APP_SERVER] {
            assert!(
                requested_root(version, Path::new(home), request("thread/start"), reply()).is_err()
            );
        }
    }
    for version in ["0.173.0-alpha.1", "0.173.1"] {
        assert!(
            requested_root(version, Path::new(HOME), request("thread/start"), reply()).is_err()
        );
    }
}

#[test]
fn protected_exec_accepts_only_pinned_initial_thread_event() {
    let event = json!({"type":"thread.started","thread_id":THREAD});
    let capture =
        |version, event| exec_root(version, Path::new(HOME), "/fixture/root".into(), event);
    assert_eq!(
        capture(CODEX_VERSION, event.clone())
            .unwrap()
            .conversation
            .to_string(),
        THREAD
    );
    assert!(capture("0.173.0", event.clone()).is_err());
    for (field, value) in [
        ("type", json!("turn.started")),
        ("thread_id", json!(Uuid::nil())),
        ("thread_id", json!(THREAD.replace('-', ""))),
        ("text", json!("thread.started")),
    ] {
        let mut changed = event.clone();
        changed[field] = value;
        assert!(capture(CODEX_VERSION, changed).is_err());
    }
    assert!(
        exec_root(
            CODEX_VERSION,
            Path::new(HOME),
            "relative".into(),
            event.clone()
        )
        .is_err()
    );
    assert!(
        exec_root(
            CODEX_VERSION,
            Path::new("/fixture/../profile"),
            "/fixture/root".into(),
            event
        )
        .is_err()
    );
}

#[test]
fn protected_capture_envelopes_reach_existing_root_binding() {
    for envelope in [
        json!({"source":"codex_app_server_request","version":CODEX_VERSION,
            "rollout_home":HOME,"request":request("thread/start"),"reply":reply()}),
        json!({"source":"codex_app_server_request","version":CODEX_VERSION,
            "rollout_home":HOME,"request":request("thread/resume"),"reply":reply()}),
        json!({"source":"codex_exec","version":CODEX_VERSION,"rollout_home":HOME,
            "workspace":"/fixture/root","event":{"type":"thread.started","thread_id":THREAD}}),
    ] {
        let capture: super::super::Capture = serde_json::from_value(envelope).unwrap();
        assert_eq!(capture.provider(), ("codex", "codex_cli"));
        assert_eq!(capture.root().unwrap().conversation.to_string(), THREAD);
    }
}

#[test]
fn current_app_server_requires_owned_request_envelope() {
    let mut start = request("thread/start");
    start["params"]["ephemeral"] = json!(false);
    let capture: super::super::Capture = serde_json::from_value(json!({
        "source":"codex_app_server_request", "version":CURRENT_APP_SERVER,
        "rollout_home":HOME, "request":start, "reply":reply()
    }))
    .unwrap();
    assert_eq!(capture.root().unwrap().conversation.to_string(), THREAD);
    let capture: super::super::Capture = serde_json::from_value(json!({
        "source":"codex_app_server", "version":CURRENT_APP_SERVER, "request_id":4,
        "thread_id":THREAD, "rollout_home":HOME, "reply":reply()
    }))
    .unwrap();
    assert!(capture.root().is_err());
}
