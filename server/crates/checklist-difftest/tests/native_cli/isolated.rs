use super::{TestService, seed_project, seed_ticket};
use crate::{
    attestation::approve_machine_target,
    identity_fixture::{Fixture, PROJECT, native_binding},
};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentTarget, KeyPurpose, PublicKey, Signature,
    encode_secret,
};
use checklist_store_identity::{Credentials, PairFinish, PairStart};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};
use uuid::Uuid;

#[path = "source.rs"]
mod source;

#[checklist_test_pg::pg_test]
#[ignore = "requires a disposable Linux qualification container with private cgroups"]
async fn pinned_claude_code_enrolls_claims_and_submits() {
    qualify("claude", false).await;
}

#[checklist_test_pg::pg_test]
#[ignore = "requires a disposable Linux qualification container with private cgroups"]
async fn pinned_codex_cli_enrolls_claims_and_submits() {
    qualify("codex", false).await;
}

#[checklist_test_pg::pg_test]
#[ignore = "requires a disposable Linux qualification container with private cgroups"]
async fn pinned_codex_shared_process_is_diagnostic_only() {
    qualify("codex", true).await;
}

async fn qualify(provider: &str, shared: bool) {
    let root = PathBuf::from(std::env::var_os("CHECKLIST_6A_SCRATCH").expect("disposable scratch"));
    assert_eq!(root.to_str(), Some("/gate-run"));
    let shim = std::env::var_os("CHECKLIST_5B_SHIM").expect("fixture shim binary");
    let root = root.join(format!("6a-{provider}-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();

    let fixture = Fixture::new().await;
    seed_project(&fixture).await;
    let service = TestService::start(&fixture).await;
    let binding = isolated_binding(provider, &workspace);
    let (key, machine) = paired_material(&fixture, &binding).await;
    let ticket = seed_ticket(&fixture).await;
    let identity = fixture.store.identity();
    let input = json!({
        "provider": provider, "root": root, "origin": service.origin, "ca_pem": service.ca,
        "shim": shim.to_str().unwrap(), "attestor_pkcs8": key, "binding": binding,
        "machine_credentials": machine,
        "installation": {"server_id":identity.server_id,"incarnation":identity.incarnation},
        "project_id": PROJECT, "task_id": ticket, "shared": shared,
    });
    let output = run_supervisor(input).await;
    assert_supervisor_result(&fixture, provider, &ticket, shared, &output).await;
}

fn isolated_binding(provider: &str, workspace: &Path) -> BrokerBinding {
    let mut binding = native_binding();
    binding.provider = provider.to_owned();
    binding.binding_scope = format!("{provider}_cli");
    binding.workspace_id = format!("native-{provider}-fixture");
    binding.conversation = Uuid::new_v4().to_string();
    binding.roles = ["worker".to_owned()].into();
    binding.capabilities = ["work_claim".into(), "work_submit".into()].into();
    let metadata = workspace.metadata().unwrap();
    binding.root_fingerprint = Digest::canonical(&(
        "checklist-cli-workspace-v1",
        &binding.root_ref,
        metadata.dev().to_string(),
        metadata.ino().to_string(),
    ))
    .unwrap();

    binding
}

async fn assert_supervisor_result(
    fixture: &Fixture,
    provider: &str,
    ticket: &str,
    shared: bool,
    output: &Output,
) {
    if shared || !output.status.success() {
        let (enrollments, claims): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM checklist.sessions WHERE provider=$1),
                    (SELECT count(*) FROM checklist.attempts WHERE project_id=$2 AND task_id=$3)",
        )
        .bind(provider)
        .bind(PROJECT)
        .bind(ticket)
        .fetch_one(&fixture.pool)
        .await
        .expect("scoped diagnostic counts");
        eprintln!("{provider}: persisted enrollments={enrollments}, claims={claims}");
        if shared {
            assert_eq!((enrollments, claims), (0, 0));
        }
    }
    assert!(output.status.success(), "{provider} native gate failed");
    let result: Value = serde_json::from_slice(&output.stdout).expect("safe qualification result");
    if shared {
        assert_eq!(result["shared_diagnostic_only"], true);
        return;
    }
    assert_eq!(result["sibling_refused"], true);
    assert_eq!(result["registry_refused"], true);
    assert_eq!(result["alternate_installation_refused"], true);
    let observed = result["conversation"].as_str().unwrap();
    let row: (String, String) = sqlx::query_as(
        "SELECT s.native_conversation_id::text, t.status_id::text
         FROM checklist.tickets t
         JOIN checklist.manifests m ON m.project_id=t.project_id AND m.task_id=t.id
         JOIN checklist.attempts a ON a.project_id=m.project_id AND a.id=m.attempt_id
         JOIN checklist.sessions s ON s.id=a.session_id
         WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&fixture.pool)
    .await
    .expect("persisted native submission");
    assert_eq!(row, (observed.to_owned(), "review".to_owned()));
}

async fn run_supervisor(input: Value) -> std::process::Output {
    let driver =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/native_cli/isolated_gate.py");
    let mut child = Command::new("/usr/bin/python3")
        .arg("-B")
        .arg(driver)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("start disposable qualification supervisor");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.to_string().as_bytes()).await.unwrap();
    drop(stdin);
    timeout(Duration::from_secs(150), child.wait_with_output())
        .await
        .expect("native qualification time limit")
        .expect("supervisor exit")
}

async fn paired_material(
    fixture: &Fixture,
    binding: &checklist_domain::identity::BrokerBinding,
) -> (Vec<u8>, Credentials) {
    let rng = SystemRandom::new();
    let bytes = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, bytes.as_ref(), &rng).unwrap();
    let public_key = PublicKey::from_sec1(key.public_key().as_ref()).unwrap();
    let target = EnrollmentTarget {
        issuer_id: format!("6a-native-{}", binding.provider),
        fingerprint: public_key.fingerprint(),
        purpose: KeyPurpose::MachineAttestation,
        generation: None,
    };
    let approval = approve_machine_target(fixture, binding, target).await;
    let proof = fixture
        .service
        .pair_challenge(
            Audience::Machine,
            PairStart {
                approval_id: approval.approval_id,
                code: approval.code.clone(),
                public_key,
            },
        )
        .await
        .unwrap();
    let mut envelope = proof.envelope;
    envelope.command_id = Uuid::new_v4();
    let signature = key.sign(&rng, &envelope.message().unwrap()).unwrap();
    let credentials = fixture
        .service
        .finish_pair(
            Audience::Machine,
            PairFinish {
                approval_id: approval.approval_id,
                code: approval.code,
                public_key,
                challenge_id: envelope.challenge_id,
                command_id: envelope.command_id,
                signature: Signature::parse(&encode_secret(signature.as_ref())).unwrap(),
            },
        )
        .await
        .unwrap();
    (bytes.as_ref().to_vec(), credentials)
}
