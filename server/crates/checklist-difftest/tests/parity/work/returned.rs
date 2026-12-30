use super::super::delivery;
use super::{
    CAPS, REVIEW, claim_args, claim_authority, data, membership, queued_ticket, seed_project,
    start_triage, status, ticket_revision, triage, wire, worker_intent,
};
use crate::{
    assembly::{Admission, Assembly, binding, send},
    identity_fixture::PROJECT,
};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn review_returns_keep_the_original_implementation_triage_and_exact_holder_notice()
{
    let server = Assembly::start().await;
    seed_project(&server).await;
    let baseline: Value = serde_json::from_str(REVIEW).expect("checked-in baseline fixture");
    let (key, machine) = server.machine(CAPS).await;
    let mut implements = binding("worker", "implementation", CAPS);
    implements.roles.insert("reviewer".to_owned());
    let mut reviews = binding("reviewer", "independent-review", CAPS);
    reviews.roles.insert("orchestrator".to_owned());
    let worker = server.enroll(&machine, &key, &implements).await;
    let mut leads = binding("worker", "implementation-lead", CAPS);
    leads.roles.insert("orchestrator".to_owned());
    let lead = server.enroll(&machine, &key, &leads).await;
    let reviewer = server.enroll(&machine, &key, &reviews).await;
    let reviewing = start_triage(
        &server,
        &reviewer,
        "Review Triage",
        "start independent Triage",
    )
    .await;
    let implementation = start_triage(
        &server,
        &lead,
        "Implementation Triage",
        "start implementation Triage",
    )
    .await;
    let test = ReviewReturn {
        server: &server,
        worker: &worker,
        lead: &lead,
        reviewer: &reviewer,
        implementation: &implementation,
        reviewing: &reviewing,
        baseline: &baseline,
    };
    for variant in [
        "reject",
        "evidence_missing",
        "not_run",
        "implementation_blocked",
        "reviewer_blocked",
        "unavailable_holder",
    ] {
        test.run_variant(variant, &machine, &key).await;
    }
}

struct ReviewReturn<'a> {
    server: &'a Assembly,
    worker: &'a Credentials,
    lead: &'a Credentials,
    reviewer: &'a Credentials,
    implementation: &'a Value,
    reviewing: &'a Value,
    baseline: &'a Value,
}

impl ReviewReturn<'_> {
    async fn run_variant(
        &self,
        variant: &str,
        machine: &Credentials,
        key: &crate::identity_fixture::Key,
    ) {
        let server = self.server;
        let task = queued_ticket(server, variant).await;
        let submission = self.submit_implementation(&task).await;
        let verdict = self.review_verdict(&task, &submission, variant).await;
        if variant == "unavailable_holder" {
            self.finish_and_revoke_holder().await;
        }
        let first = self.record_verdict(&verdict, variant).await;
        if self.check_return(&task, &first, variant).await {
            let replacement = server
                .enroll(machine, key, &binding("worker", "new-implementer", CAPS))
                .await;
            let revision = ticket_revision(server, &task).await;
            data(
                worker_intent(
                    server,
                    &replacement,
                    "work_claim",
                    &claim_args(&task, revision),
                )
                .await,
                "another implementer can claim the returned ticket",
            )
            .await;
        }
    }

    async fn submit_implementation(&self, task: &str) -> Value {
        let Self {
            server,
            worker,
            lead,
            implementation,
            ..
        } = *self;
        let implementation_revision: i64 = sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(implementation["id"].as_str().unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        data(
            worker_intent(
                server,
                lead,
                "group_membership",
                &json!({
                    "triage_id":implementation["id"],"expected_revision":implementation_revision,
                    "changes":[{"task_id":task,"expected_task_revision":1,"action":"add"}]
                }),
            )
            .await,
            "implementation orchestrator allocates the ticket",
        )
        .await;
        let revision = ticket_revision(server, task).await;
        let claim = data(
            worker_intent(server, worker, "work_claim", &claim_args(task, revision)).await,
            "claim",
        )
        .await;
        assert_eq!(
            membership(server, task).await.as_deref(),
            implementation["id"].as_str()
        );
        let mut args = claim_authority(&claim);
        args["acceptance_revision"] = json!(1);
        args["evidence_manifest"] =
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}});
        data(
            worker_intent(server, worker, "work_submit", &args).await,
            "submit target",
        )
        .await
    }

    async fn review_verdict(&self, task: &str, submission: &Value, variant: &str) -> Value {
        let Self {
            server,
            worker,
            reviewer,
            reviewing,
            baseline,
            ..
        } = *self;
        let manifest = submission["manifest_id"]
            .as_str()
            .expect("immutable submission ID");
        let request: String = sqlx::query_scalar("SELECT id::text FROM checklist.review_requests
            WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='review' AND state='queued'")
            .bind(PROJECT).bind(task).bind(manifest).fetch_one(&server.db.pool).await.unwrap();
        let mut review_args = json!({"task_id":task,"expected_revision":submission["task"]["revision"],
            "phase":"review","review_request_id":request,"target_manifest_id":manifest,"gate":"review"});
        let original = review_args.clone();
        review_args["target_manifest_id"] = json!(Uuid::new_v4());
        let (_, denied) =
            wire(worker_intent(server, reviewer, "work_claim", &review_args).await).await;
        assert_eq!(
            denied["error"]["code"], "REVIEW_TARGET_MISMATCH",
            "{variant}"
        );
        let (_, denied) = wire(worker_intent(server, worker, "work_claim", &original).await).await;
        assert_eq!(
            denied["error"]["code"], baseline["independence"]["current_holder"],
            "{variant}"
        );
        let claim = data(
            worker_intent(server, reviewer, "work_claim", &original).await,
            "review claim",
        )
        .await;
        assert_eq!(
            membership(server, task).await.as_deref(),
            reviewing["id"].as_str()
        );
        return_verdict(&claim, &request, manifest, variant)
    }

    async fn finish_and_revoke_holder(&self) {
        let Self {
            server,
            worker,
            lead,
            implementation,
            ..
        } = *self;
        let current = triage(
            server,
            &format!("/v1/projects/{PROJECT}/triages"),
            implementation["id"].as_str().unwrap(),
        )
        .await;
        data(
            worker_intent(server, lead, "triage_orchestrate", &json!({
                "action":"finish","triage_id":implementation["id"],"expected_revision":current["revision"]
            })).await,
            "finish original implementation Triage before pickup-only return",
        ).await;
        server.revoke(worker, None).await;
    }

    async fn record_verdict(&self, verdict: &Value, variant: &str) -> Value {
        let Self {
            server, reviewer, ..
        } = *self;
        let admission = server.mint(reviewer).await;
        let submit = |intent: &Admission| {
            server.command("review_record", Some(PROJECT), verdict, reviewer, intent)
        };
        let first = data(send(submit(&admission)).await, "record review verdict").await;
        let replay = data(send(submit(&admission)).await, "same verdict admission").await;
        assert_eq!(first, replay, "{variant} review receipt changed on replay");
        first
    }

    async fn check_return(&self, task: &str, first: &Value, variant: &str) -> bool {
        let Self {
            server, baseline, ..
        } = *self;
        let saved: Vec<(String, bool)> = sqlx::query_as(
            "SELECT id,pickup_pending FROM checklist.messages
             WHERE project_id=$1 AND task_id=$2 AND details->>'protected_notice'='verdict'",
        )
        .bind(PROJECT)
        .bind(task)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        let notice = first["return_notice_message_id"]
            .as_str()
            .or_else(|| first["implementation_return"]["message_id"].as_str());
        let current = status(server, task).await;
        if variant == "unavailable_holder" {
            let expected = &baseline["verdicts"][variant];
            assert_eq!(current, expected["status"]);
            assert_eq!(
                first["implementation_return"]["state"],
                expected["return_state"]
            );
            assert!(first["implementation_return"]["claim_token"].is_null());
            assert!(membership(server, task).await.is_none());
            let notice = notice.expect("saved pickup-only return");
            assert_eq!(saved, [(notice.to_owned(), true)]);
            delivery::assert_deliveries(server, notice, "queued", &[]).await;
            return true;
        }
        self.check_current_holder_return(task, variant, &current, notice, &saved)
            .await;
        assert!(first["implementation_return"].get("claim_token").is_none());
        false
    }

    async fn check_current_holder_return(
        &self,
        task: &str,
        variant: &str,
        current: &str,
        notice: Option<&str>,
        saved: &[(String, bool)],
    ) {
        let Self {
            server,
            worker,
            lead,
            implementation,
            reviewing,
            baseline,
            ..
        } = *self;
        let paired = &baseline["return_triage"][variant];
        assert_eq!(current, paired["status"], "{variant}");
        let expected_triage = match paired["membership"].as_str().unwrap() {
            "implementation" => implementation["id"].as_str(),
            "review" | "reviewing" => reviewing["id"].as_str(),
            "none" => None,
            _ => panic!("unexpected paired Triage value"),
        };
        assert_eq!(
            membership(server, task).await.as_deref(),
            expected_triage,
            "{variant}"
        );
        assert_eq!(json!(saved.len()), paired["notice"]["count"], "{variant}");
        let recipients: Vec<_> = paired["notice"]["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|role| match role.as_str().unwrap() {
                "holder" => (worker, "handler"),
                "orchestrator" => (lead, "triage_orchestrator"),
                _ => panic!("unexpected Swift recipient role {role}"),
            })
            .collect();
        match notice {
            Some(notice) => {
                assert_eq!(saved, [(notice.to_owned(), false)]);
                delivery::assert_deliveries(server, notice, "queued", &recipients).await;
            }
            None => {
                assert!(saved.is_empty() && recipients.is_empty(), "{variant}");
            }
        }
    }
}

fn return_verdict(claim: &Value, request: &str, manifest: &str, variant: &str) -> Value {
    let mut verdict = claim_authority(claim);
    verdict["review_request_id"] = json!(request);
    verdict["target_manifest_id"] = json!(manifest);
    verdict["gate"] = json!("review");
    verdict["checks"] = json!([]);
    verdict["verdict"] = json!(match variant {
        "implementation_blocked" | "reviewer_blocked" => "blocked",
        "unavailable_holder" => "evidence_missing",
        other => other,
    });
    match variant {
        "implementation_blocked" => {
            verdict["blocked_on"] = json!("implementation");
            verdict["reason"] = json!("Implementation data required");
        }
        "not_run" => {
            verdict["check"] = json!("Synthetic observation");
            verdict["reason"] = json!("Missing fixture");
        }
        "evidence_missing" | "unavailable_holder" => {
            verdict["reason"] = json!("Supplemental fixture required");
        }
        _ => {}
    }
    verdict
}
