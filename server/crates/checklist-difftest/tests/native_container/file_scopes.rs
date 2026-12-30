use super::{Case, OTHER_PROJECT, PROJECT, work};
use checklist_domain::{
    authority::{
        Access, FILE_SCOPE_PURPOSE, FileScope, FileScopeBinding, FileScopeReport, SignedFileScopes,
    },
    identity::{Envelope, Origin},
};
use checklist_store_admission::{Admission, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const ORIGIN: &str = "https://identity.example";

#[checklist_test_pg::pg_test]
async fn signed_files_require_the_primary_workspace_project() {
    let case = Case::new("codex", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let args = json!({"task_id":"scoped","phase":"implementation","expected_revision":1,
        "file_scopes":[{"path":"src/lib.rs","access":"write"}]});
    work::seed_ticket(&case, PROJECT, "scoped", "queued").await;
    let result = scoped_claim(&case, PROJECT, &args, ProofCase::Valid).await;
    let Terminal::Success(ReceiptBody::Inline(claim)) = result else {
        panic!("expected the same-project reservation");
    };
    assert_eq!(
        claim["file_scopes"][0]["canonical_key"],
        "/approved/src/lib.rs"
    );
    for project in [OTHER_PROJECT, &wildcard] {
        work::seed_ticket(&case, project, "scoped", "queued").await;
        let result = scoped_claim(&case, project, &args, ProofCase::Valid).await;
        assert_reason(result, "workspace_project_mismatch");
        let claim = case
            .http
            .call(
                &case.fixture,
                &case.child,
                "work_claim",
                json!({"project_id":project,"task_id":"scoped","expected_revision":1}),
            )
            .await;
        assert_eq!(claim["task"]["status_category"], "active");
    }
}

#[checklist_test_pg::pg_test]
async fn missing_proof_and_invalid_signature_have_distinct_reasons() {
    let case = Case::new("codex", false, false).await;
    work::seed_ticket(&case, PROJECT, "proof", "queued").await;
    let args = json!({"task_id":"proof","expected_revision":1,
        "file_scopes":[{"path":"src/lib.rs","access":"write"}]});
    let (_, reply) = case
        .http
        .command(
            &case.fixture,
            &case.child,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":"proof","expected_revision":1,
            "file_scopes":args["file_scopes"]}),
        )
        .await;
    assert_eq!(reply["error"]["code"], "FILE_ACCESS_REQUIRED", "{reply}");
    assert_eq!(
        reply["error"]["details"]["reason"], "file_scope_proof_required",
        "{reply}"
    );
    assert_reason(
        scoped_claim(&case, PROJECT, &args, ProofCase::InvalidProject).await,
        "file_scope_proof_invalid",
    );
    assert_reason(
        scoped_claim(&case, PROJECT, &args, ProofCase::Expired).await,
        "file_scope_proof_expired",
    );
}

#[derive(Clone, Copy)]
enum ProofCase {
    Valid,
    InvalidProject,
    Expired,
}

fn assert_reason(result: Terminal, expected: &str) {
    let Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    } = result
    else {
        panic!("expected a structured file scope rejection");
    };
    assert_eq!(code, "FILE_ACCESS_REQUIRED");
    assert_eq!(details["reason"], expected);
    assert!(details["next_step"].is_string());
}

async fn scoped_claim(case: &Case, project: &str, args: &Value, mode: ProofCase) -> Terminal {
    let service = &case.fixture.service;
    let access = &case.child.access_token;
    let (admission, binding, _) = service.mint_for_file_scopes(access, None).await.unwrap();
    assert_eq!(binding.workspace_id, case.binding.workspace_id);
    let report = report(binding);
    let signed_project = match mode {
        ProofCase::InvalidProject => "wrong-project",
        ProofCase::Valid | ProofCase::Expired => project,
    };
    let offset = match mode {
        ProofCase::Expired => Duration::seconds(-5),
        ProofCase::Valid | ProofCase::InvalidProject => Duration::seconds(30),
    };
    let envelope = envelope(case, signed_project, args, &admission, &report, offset);
    let proof = json!(SignedFileScopes {
        signature: case.key.sign(&envelope),
        expires_at: envelope.expires_at,
        report,
    });
    let origin = Origin::parse(ORIGIN).unwrap();
    let mutation = Mutation {
        command_id: &admission.command_id.to_string(),
        admission: Some(admission.proof()),
        signature: None,
    };
    let receipt = service
        .write_workflow(
            access,
            project,
            "work_claim",
            args,
            (mutation, Some((&origin, &proof))),
        )
        .await
        .unwrap();
    let ReceiptOutcome::Terminal(result) = receipt.outcome else {
        panic!("expected a terminal claim receipt");
    };
    result
}

fn report(binding: FileScopeBinding) -> FileScopeReport {
    let storage = "fleet-ext4-0000000000000001";
    FileScopeReport {
        binding,
        root: "/approved".into(),
        storage: storage.into(),
        files: vec![FileScope {
            storage_id: storage.into(),
            canonical_path: "/approved/src/lib.rs".into(),
            declared_path: "/approved/src/lib.rs".into(),
            access: Access::Write,
        }],
    }
}

fn envelope(
    case: &Case,
    project: &str,
    args: &Value,
    admission: &Admission,
    report: &FileScopeReport,
    offset: Duration,
) -> Envelope {
    let identity = case.fixture.store.identity();
    let command = admission.command_id.as_uuid();
    let nonce = admission.proof().strip_prefix("v1.").unwrap();
    let expires_at = (OffsetDateTime::now_utc() + offset)
        .replace_nanosecond(0)
        .unwrap()
        .format(&Rfc3339)
        .unwrap();
    let payload_sha256 = report.payload(args.as_object().unwrap()).unwrap();
    serde_json::from_value(json!({
        "v": 1,
        "purpose": FILE_SCOPE_PURPOSE,
        "server_id": identity.server_id,
        "incarnation": identity.incarnation,
        "origin": ORIGIN,
        "issuer_id": case.machine.issuer_id,
        "issuer_generation": case.machine.issuer_generation,
        "challenge_id": command,
        "challenge_nonce": nonce,
        "expires_at": expires_at,
        "method": "work_claim",
        "project_id": project,
        "command_id": command,
        "payload_sha256": payload_sha256
    }))
    .unwrap()
}
