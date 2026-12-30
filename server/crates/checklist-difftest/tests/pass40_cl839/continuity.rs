//! Live PostgreSQL 19 verification of Claude compaction continuity and session isolation (CL-839).

use super::env::{Cl839Env, EPIC_ID, TASK_KEEP, TRIAGE_ID, assert_secrets_absent};
use crate::suite_pass40_cl839::identity_fixture::PROJECT;
use checklist_domain::identity::Audience;
use serde_json::json;

pub(crate) async fn run_continuity_and_isolation(env: &mut Cl839Env) {
    let root_binding = env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-canonical-root");
    let before = env.enroll_primary(&root_binding).await;

    // 1. Establish Triage orchestration and an active ticket claim before compaction.
    env.ok(
        &before,
        "triage_orchestrate",
        json!({"project_id": PROJECT, "triage_id": TRIAGE_ID, "expected_revision": 1, "action": "start"}),
    )
    .await;
    let (attempt_id, claim_token, _) = env.claim_task(&before, TASK_KEEP).await;
    env.ok(
        &before,
        "work_checkpoint",
        json!({
            "project_id": PROJECT,
            "attempt_id": attempt_id,
            "claim_token": claim_token,
            "progress": "Before compaction into a new transcript file"
        }),
    )
    .await;

    // 2. Host verifies compaction lineage NEW.jsonl -> OLD.jsonl and re-enrolls the SAME
    //    canonical root conversation on the new provider process.
    let after = env.enroll_primary(&root_binding).await;
    assert_eq!(
        after.issuer_id, before.issuer_id,
        "must keep same Checklist session"
    );
    assert_ne!(after.issuer_generation, before.issuer_generation);
    assert!(
        env.fixture
            .service
            .authenticate(&before.access_token, Audience::Agent)
            .await
            .is_err(),
        "prior generation access token must be fenced"
    );

    // 3. Original claim_token and attempt_id continue working with zero takeover.
    env.ok(
        &after,
        "work_checkpoint",
        json!({
            "project_id": PROJECT,
            "attempt_id": attempt_id,
            "claim_token": claim_token,
            "progress": "After compaction into a new transcript file, same session kept"
        }),
    )
    .await;

    // 4. Triage role is either immediately usable or recovered via one named resume command
    //    without a takeover.
    verify_triage_continuity(env, &after).await;

    // 5. Negative isolation: a different conversation and a subagent CANNOT get these claims.
    verify_foreign_conversation_blocked(env, &after, (&attempt_id, &claim_token)).await;
    verify_subagent_blocked(env, &after, (&attempt_id, &claim_token)).await;
}

async fn verify_triage_continuity(env: &Cl839Env, session: &checklist_store_identity::Credentials) {
    let create_args = json!({
        "project_id": PROJECT,
        "epic_id": EPIC_ID,
        "triage_id": TRIAGE_ID,
        "title": "Post-compaction ticket in orchestrated Triage"
    });
    let (is_err, reply) = env
        .call_raw(session, "task_create", create_args.clone())
        .await;
    if !is_err {
        return;
    }
    // If Triage orchestration requires explicit resume after re-enrollment, the refusal
    // must name the exact ready resume command and it must succeed without takeover.
    assert_eq!(
        reply["error"]["code"], "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED",
        "{reply}"
    );
    let next = &reply["recovery"]["next_action"];
    assert_eq!(next["tool"], "triage_orchestrate", "{reply}");
    assert_eq!(next["arguments"]["action"], "resume", "{reply}");
    env.ok(session, "triage_orchestrate", next["arguments"].clone())
        .await;
    env.ok(session, "task_create", create_args).await;
}

async fn verify_foreign_conversation_blocked(
    env: &Cl839Env,
    root: &checklist_store_identity::Credentials,
    (attempt_id, claim_token): (&str, &str),
) {
    let secrets = [claim_token, root.access_token.as_str()];
    let other_binding = env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-other-conv");
    let other = env.enroll_primary(&other_binding).await;
    assert_ne!(other.issuer_id, root.issuer_id);
    let other_err = env
        .err(
            &other,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": attempt_id,
                "claim_token": claim_token,
                "progress": "Unauthorized attempt from another conversation"
            }),
        )
        .await;
    assert_eq!(other_err["error"]["code"], "STALE_CLAIM", "{other_err}");
    assert_eq!(
        other_err["error"]["details"]["stale_reason"],
        "another_holder"
    );
    assert_secrets_absent(&other_err, &secrets);

    let triage_err = env
        .err(
            &other,
            "task_create",
            json!({
                "project_id": PROJECT,
                "epic_id": EPIC_ID,
                "triage_id": TRIAGE_ID,
                "title": "Unauthorized triage add"
            }),
        )
        .await;
    assert_eq!(
        triage_err["error"]["code"], "TRIAGE_ORCHESTRATED",
        "{triage_err}"
    );
}

async fn verify_subagent_blocked(
    env: &Cl839Env,
    root: &checklist_store_identity::Credentials,
    (attempt_id, claim_token): (&str, &str),
) {
    let secrets = [claim_token, root.access_token.as_str()];
    let mut sub_binding = env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-canonical-root");
    sub_binding.subagent = Some("agent-sub-1".into());
    sub_binding.parent_session = Some(root.issuer_id.clone());
    sub_binding.roles = ["worker".to_owned()].into_iter().collect();
    let subagent = env.enroll_primary(&sub_binding).await;
    assert_ne!(subagent.issuer_id, root.issuer_id);
    let sub_err = env
        .err(
            &subagent,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": attempt_id,
                "claim_token": claim_token,
                "progress": "Subagent trying to checkpoint root claim"
            }),
        )
        .await;
    assert_eq!(sub_err["error"]["code"], "STALE_CLAIM", "{sub_err}");
    assert_eq!(
        sub_err["error"]["details"]["stale_reason"], "another_holder",
        "subagent must never be treated as a new session of the root conversation: {sub_err}"
    );
    assert_eq!(sub_err["error"]["details"]["same_conversation"], false);
    assert_secrets_absent(&sub_err, &secrets);
}
