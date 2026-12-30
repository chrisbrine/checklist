//! Signed `source_capture_register` and shared assertion helpers for CL-839 f-1 tests.

use super::env::Cl839Env;
use crate::suite_pass40_cl839::identity_fixture::PROJECT;
use checklist_domain::identity::{Audience, Digest, Envelope, Origin};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal};
use checklist_store_identity::Credentials;
use checklist_store_native::source_capture::{METHOD, PreparedRegistration};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub(crate) fn release_args(att: &str, tok: &str) -> Value {
    json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "reason": "stale release"})
}

pub(crate) fn submit_args(task: &str, att: &str, tok: &str, rev: i64) -> Value {
    json!({
        "project_id": PROJECT, "task_id": task, "attempt_id": att, "claim_token": tok,
        "expected_revision": rev, "acceptance_revision": 1,
        "evidence_manifest": {
            "kind": "decision", "artifact_refs": [],
            "checks": [{"name": "unit", "result": "passed"}],
            "decision": {"text": "Verified for CL-839."}
        },
        "acceptance_evidence": []
    })
}

pub(crate) fn pass_draft(tmpl: &Value, tok: &str, rep: &Value) -> Value {
    let art_id = rep["artifact_id"]
        .as_str()
        .or_else(|| rep["id"].as_str())
        .unwrap();
    let ev = json!([{"artifact_id": art_id, "sha256": rep["sha256"]}]);
    let mut draft = tmpl["draft_review"].clone();
    draft["claim_token"] = json!(tok);
    draft["verdict"] = json!("pass");
    draft["findings"] = json!([]);
    draft["final_report"] = json!("Independent pass.");
    draft["inspected_images"] = json!([]);
    let a = draft["review_assessment"].as_object_mut().unwrap();
    a.insert("evidence_refs".into(), ev.clone());
    a.insert(
        "all_applicable_project_requirements_assessed".into(),
        json!(true),
    );
    a.insert("additional_requirements".into(), json!([]));
    for row in draft["review_assessment"]["project_requirements"]
        .as_array_mut()
        .unwrap()
    {
        row["result"] = json!("pass");
        row["rationale"] = json!("Verified.");
        row["evidence_refs"] = ev.clone();
    }
    draft
}

pub(crate) async fn capture_stale(
    env: &Cl839Env,
    agent: &Credentials,
    target: (&str, &str, i64, i64, &str, &str),
) -> Value {
    let admission = env
        .fixture
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let origin = Origin::parse(&env.origin).unwrap();
    let expires = (OffsetDateTime::now_utc().replace_nanosecond(0).unwrap()
        + Duration::seconds(30))
    .format(&Rfc3339)
    .unwrap();
    let report = build_capture_report(target);
    let sig = sign_capture(
        env,
        &origin,
        (admission.command_id.as_uuid(), admission.proof()),
        &expires,
        &report,
    );
    let args = json!({"report": report, "expires_at": expires, "signature": sig});
    let reg = PreparedRegistration::parse(
        &origin,
        &args,
        &admission.command_id.to_string(),
        Some(admission.proof()),
    )
    .unwrap()
    .bind(
        PROJECT,
        &agent.issuer_id,
        agent.issuer_generation.parse().unwrap(),
    );
    let mut tx = env.fixture.pool.begin().await.unwrap();
    let out = reg.apply(&mut tx).await.unwrap();
    let CommandOutcome::Complete(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    }) = out.outcome
    else {
        panic!("expected inline STALE_CLAIM failure");
    };
    assert_eq!(code, "STALE_CLAIM", "{details}");
    details
}

fn build_capture_report(
    (task, att, ticket_rev, att_rev, ws_id, root_ref): (&str, &str, i64, i64, &str, &str),
) -> Value {
    let digest = Digest::hash(b"cl839 capture");
    json!({
        "task_id": task, "attempt_id": att,
        "ticket_revision": ticket_rev, "attempt_revision": att_rev,
        "workspace_id": ws_id, "root_fingerprint": Digest::hash(root_ref.as_bytes()),
        "object_id": Uuid::new_v4(), "object_version": 1,
        "capture": {
            "bytes": 1, "archive_sha256": digest, "sha256": digest, "base_revision": null,
            "index_sha256": digest, "git_path": "/usr/bin/git",
            "git_version": "git version 2.43.0", "instruction_refs": []
        }
    })
}

fn sign_capture(
    env: &Cl839Env,
    origin: &Origin,
    (command_id, proof): (Uuid, &str),
    expires: &str,
    report: &Value,
) -> String {
    let identity = env.fixture.store.identity();
    let envelope = Envelope {
        v: 1,
        purpose: "source_capture".into(),
        server_id: identity.server_id,
        incarnation: identity.incarnation,
        origin: origin.as_str().into(),
        issuer_id: env.machine_creds.issuer_id.clone(),
        issuer_generation: env.machine_creds.issuer_generation.clone(),
        challenge_id: command_id,
        challenge_nonce: proof.strip_prefix("v1.").unwrap().into(),
        expires_at: expires.into(),
        method: METHOD.into(),
        project_id: Some(PROJECT.into()),
        command_id,
        payload_sha256: Digest::canonical(report).unwrap(),
    };
    env.machine_key.wire_signature(&envelope)
}

pub(crate) fn assert_another_holder(
    err: &Value,
    task: &str,
    rev: i64,
    holder: Option<&str>,
    owner: bool,
) {
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "another_holder", "{err}");
    assert_eq!(d["task_id"], task);
    assert_eq!(d["current_revision"], rev);
    if owner {
        assert_eq!(d["holder_is_owner"], true, "{err}");
    } else if let Some(h) = holder {
        assert_eq!(d["holder_session_id"], h, "{err}");
    }
    let next = &err["recovery"]["next_action"];
    assert_eq!(next["tool"], "task_context", "{err}");
    assert!(
        next["action_template"].is_null(),
        "must not suggest takeover: {err}"
    );
}

pub(crate) fn assert_same_conv_takeover(err: &Value, task: &str, rev: i64) {
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "same_conversation_new_session", "{err}");
    assert_eq!(d["same_conversation"], true);
    assert_eq!(d["task_id"], task);
    assert_eq!(d["current_revision"], rev);
    assert_eq!(
        err["recovery"]["next_action"]["action_template"]["tool"], "work_takeover",
        "{err}"
    );
}

pub(crate) fn assert_ended(err: &Value, task: &str, rev: i64, state: &str, tpl: Option<&str>) {
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "ended_attempt", "{err}");
    assert_eq!(d["task_id"], task);
    assert_eq!(d["current_revision"], rev);
    assert_eq!(d["attempt_state"], state, "{err}");
    let next = &err["recovery"]["next_action"];
    match tpl {
        Some(tool) => assert_eq!(next["action_template"]["tool"], tool, "{err}"),
        None => assert!(
            next["action_template"].is_null(),
            "must not suggest mutation: {err}"
        ),
    }
}
