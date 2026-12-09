use super::verify_playtest_reuse;
use crate::manifest::playtest_files;
use checklist_store_projects::Fault;
use serde_json::{Value, json};

const OLD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn file(id: &str) -> Value {
    json!({"artifact_id": id, "sha256": OLD})
}

fn bundle(build_id: &str, build_sha: &str, log: &str) -> Value {
    json!({"build": {"artifact_id": build_id, "sha256": build_sha, "build_id": "1",
        "version": "1", "platform": "mac"}, "scenario": file("scenario"), "log": file(log),
        "state_files": [file("state")], "screenshots": [file("shot")]})
}

#[test]
fn a_new_build_refuses_reused_run_files_but_not_the_scenario_or_build() {
    let prior = bundle("old-build", OLD, "old-log");
    // The scenario and the build file may repeat; only run files must be new.
    let next = bundle("old-log", NEW, "new-log");
    let reuse = |next: &Value| {
        let files = playtest_files(next).unwrap();
        verify_playtest_reuse(next, &files, vec![prior.clone()])
    };
    let mut next = next;
    next["state_files"] = json!([file("new-state")]);
    next["screenshots"] = json!([file("new-shot")]);
    assert!(reuse(&next).is_ok());
    next["log"] = file("old-log-again");
    next["screenshots"] = json!([file("shot")]);
    let Err(Fault::Rule("EVIDENCE_STALE", details)) = reuse(&next) else {
        panic!("run evidence from another build must be refused");
    };
    assert_eq!(details["reason"], "playtest_build_changed");
    assert_eq!(details["expected"]["build_sha256"], NEW);
    assert_eq!(details["actual"]["reused_evidence_build_sha256"], OLD);
    assert!(details["next_step"].is_string());
}
