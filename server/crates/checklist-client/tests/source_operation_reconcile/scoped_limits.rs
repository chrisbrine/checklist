//! Integration tests for scoped `work_source_capture` (`include_paths`) and
//! structured `SOURCE_LIMIT_EXCEEDED` refusals with zero server writes (CL-994).

use crate::harness::{
    FixtureIds, admit_reply, call_shared, capture_call, start_mock, test_binding, test_machine,
    ticket_reply,
};
use checklist_client::commands::mcp::channel::{SharedEnrollment, SourceCapture, StagedFile};
use checklist_client_transport::source::{
    failure::{failure_reply, stage_failure},
    selection::SourceSelection,
};
use checklist_domain::source_capture::{MAX_SOURCE_BYTES, SourceLimitDetails, limit_error};
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

struct RecordingLimitHost(Arc<Mutex<Vec<Vec<String>>>>);

impl SourceCapture for RecordingLimitHost {
    fn stage_scoped(
        &self,
        include_paths: &[String],
        _: &[String],
        _: Instant,
    ) -> io::Result<(StagedFile, Value)> {
        self.0.lock().unwrap().push(include_paths.to_vec());
        Err(limit_error(SourceLimitDetails::archive_bytes(
            MAX_SOURCE_BYTES + 4096,
            MAX_SOURCE_BYTES,
        )))
    }
}

#[test]
fn include_paths_selection_rejects_empty_and_escaping_paths_without_echo() {
    let attempt = Uuid::new_v4().to_string();
    for bad in [
        json!([]),
        json!("private"),
        json!(["a", "../private"]),
        json!(["/private"]),
        json!(["a/.Git/private"]),
    ] {
        let args = json!({
            "project_id": "proj", "task_id": "CL-994", "attempt_id": attempt,
            "ticket_revision": 1, "attempt_revision": 1, "include_paths": bad,
        });
        let reply = SourceSelection::parse(&args, &json!(1)).err().expect("invalid");
        let err = &reply["result"]["structuredContent"]["error"];
        assert_eq!((&err["code"], &err["details"]["field"]), (&json!("INVALID_INPUT"), &json!("include_paths")));
        assert!(!reply.to_string().contains("private"));
    }
    let a = SourceSelection::parse(&json!({
        "project_id": "proj", "task_id": "CL-994", "attempt_id": attempt,
        "ticket_revision": 1, "attempt_revision": 1, "include_paths": ["src/claim"],
    }), &json!(1)).unwrap();
    let b = SourceSelection::parse(&json!({
        "project_id": "proj", "task_id": "CL-994", "attempt_id": attempt,
        "ticket_revision": 1, "attempt_revision": 1, "include_paths": ["src/other"],
    }), &json!(1)).unwrap();
    assert_eq!(a.include_paths, vec!["src/claim"]);
    assert!(!a.matches_request(b));
}

#[test]
fn stage_failure_preserves_git_stdout_limit_details() {
    let failure = stage_failure(limit_error(SourceLimitDetails::git_output(
        "git_stdout_bytes",
        25_165_825,
        25_165_824,
        "ls-tree",
    )));
    let reply = failure_reply(json!(1), failure);
    let sc = &reply["result"]["structuredContent"];
    assert_eq!(sc["error"]["code"], "SOURCE_LIMIT_EXCEEDED");
    assert_eq!(sc["error"]["details"]["dimension"], "git_stdout_bytes");
    assert_eq!(sc["error"]["details"]["measured_at_least"], true);
    assert_eq!(sc["error"]["details"]["git_command"], "ls-tree");
    assert!(sc["error"]["details"]["next_action"].as_str().unwrap().contains("include_paths"));
}

#[tokio::test]
async fn channel_work_source_capture_passes_include_paths_and_refuses_limit_with_zero_writes() {
    let ids = FixtureIds::new();
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 3)
            .into_iter()
            .chain([ticket_reply(), admit_reply(ids.reg), ticket_reply()])
            .collect()
    })
    .await;
    let mut machine = test_machine(&origin, &ids);
    let seen_scopes = Arc::new(Mutex::new(Vec::new()));
    let src: Arc<dyn SourceCapture> = Arc::new(RecordingLimitHost(Arc::clone(&seen_scopes)));
    let mut verify = async |_| Ok(None);
    let mut session = SharedEnrollment::enroll(&machine, &test_binding(), &mut verify, Some(src))
        .await
        .unwrap();
    let mut call = capture_call();
    call["params"]["arguments"]["include_paths"] = json!(["src/claim"]);
    let reply = call_shared(&mut machine, &mut session, call, Duration::from_secs(3)).await;
    assert_eq!(*seen_scopes.lock().unwrap(), vec![vec!["src/claim".to_owned()]]);
    let sc = &reply["result"]["structuredContent"];
    assert_eq!(sc["write_outcome"], "rejected_before_execution");
    assert_eq!(sc["error"]["code"], "SOURCE_LIMIT_EXCEEDED");
    assert_eq!(sc["error"]["details"]["dimension"], "archive_bytes");
    assert_eq!(sc["error"]["details"]["measured"], MAX_SOURCE_BYTES + 4096);
    assert_eq!(sc["error"]["details"]["limit"], MAX_SOURCE_BYTES);
    let seen = reqs.await.unwrap();
    assert!(seen.iter().all(|r| !r.path.contains("/uploads") && !r.path.contains("source_capture_register")));
}
