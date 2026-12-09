use super::{
    Credentials, Fixture, ORIGIN, PROJECT, ReadError, Receipt, RegistrationContext, assert_failure,
    claim_task, configure_backend, enroll, seed, success, workflow,
};
use crate::objects::Gateway;
use checklist_domain::identity::Origin;
use serde_json::{Value, json};
use std::{fs, path::Path};

/// The same real Git capture, attested by a container host issuer. The
/// container scopes publish source evidence with proof level `container_host`.
pub(crate) async fn exercise_container(root: &Path) {
    let archive = fs::read(root.join("6d-source.archive")).unwrap();
    let capture: Value =
        serde_json::from_slice(&fs::read(root.join("6d-source.json")).unwrap()).unwrap();
    assert_eq!(capture["binding"]["provider"], "codex");
    let accepted = scoped(&capture, "codex", "codex_container");
    let (record, evidence) = register_and_submit(&archive, &accepted).await;
    assert_eq!(record["binding_scope"], "codex_container");
    assert_eq!(record["proof_level"], "container_host");
    for field in ["binding_scope", "proof_level", "sha256", "machine_id"] {
        assert_eq!(evidence[field], record[field], "manifest {field}");
    }
    // A provider that does not own the container scope cannot publish.
    let mismatched = scoped(&capture, "claude", "codex_container");
    assert_failure(register(&archive, &mismatched).await.result, "STALE_CLAIM");
}

fn scoped(capture: &Value, provider: &str, scope: &str) -> Value {
    let mut capture = capture.clone();
    capture["binding"]["provider"] = json!(provider);
    capture["binding"]["binding_scope"] = json!(scope);
    capture
}

struct Case {
    fixture: Fixture,
    _gateway: Gateway,
    worker: Credentials,
    task: String,
    claim: Value,
    result: Result<Receipt, ReadError>,
}

async fn register(archive: &[u8], capture: &Value) -> Case {
    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (key, machine, worker, _) = enroll(&fixture, capture).await;
    let task = seed(&fixture).await;
    let claim = claim_task(&fixture, &worker, &task).await;
    let upload = gateway
        .put(&fixture, &worker.issuer_id, &task, archive, true)
        .await;
    let context = RegistrationContext {
        fixture: &fixture,
        worker: &worker,
        machine: &machine,
        key: &key,
        capture,
    };
    let admission = context.admission().await;
    let args = context.attest(&admission, &task, &claim, &upload);
    let origin = Origin::parse(ORIGIN).unwrap();
    let result = context.register(&origin, &admission, &args).await;
    Case {
        fixture,
        _gateway: gateway,
        worker,
        task,
        claim,
        result,
    }
}

async fn register_and_submit(archive: &[u8], capture: &Value) -> (Value, Value) {
    let Case {
        fixture,
        _gateway,
        worker,
        task,
        claim,
        result,
    } = register(archive, capture).await;
    let registration = success(result);
    let record: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family='source_capture' AND state='verified'",
    )
    .bind(PROJECT)
    .bind(registration["capture_id"].as_str().unwrap())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let submitted = success(
        workflow(
            &fixture,
            &worker,
            "work_submit",
            json!({
                "task_id":task, "attempt_id":claim["id"], "claim_token":claim["claim_token"],
                "expected_revision":claim["task"]["revision"], "acceptance_revision":1,
                "evidence_manifest":{"kind":"source","source_capture":{
                    "capture_id":registration["capture_id"],"sha256":registration["sha256"],
                }},
            }),
        )
        .await,
    );
    let evidence: Value = sqlx::query_scalar(
        "SELECT details->'evidence'->'source_capture' FROM checklist.manifests
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(submitted["manifest_id"].as_str().unwrap())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    (record, evidence)
}
