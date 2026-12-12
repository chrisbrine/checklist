use super::{State, one_workspace};
use checklist_domain::identity::{Attestor, Digest, Envelope, PublicKey, Signature, encode_secret};
use serde_json::{Value, json};
use uuid::Uuid;

const ISSUER: &str = "fixture-container-issuer";
pub(crate) const PROJECT: &str = "fixture-project";

pub(crate) fn issuer() -> (State, PublicKey) {
    let bytes = Attestor::generate_key().unwrap();
    let key = Attestor::from_pkcs8(&bytes).unwrap().public_key();
    let mut record = one_workspace();
    record["attestor_pkcs8"] = json!(bytes);
    record["machine_credentials"] = json!({"issuer_id": ISSUER, "issuer_generation": "2"});
    (State::new(&record), key)
}

pub(crate) fn admission() -> (Uuid, String) {
    (Uuid::new_v4(), format!("v1.{}", encode_secret(&[7; 32])))
}

pub(crate) fn envelope(
    state: &State,
    (command, proof): (Uuid, &str),
    args: &Value,
    generation: &str,
) -> Envelope {
    let record = state.raw();
    serde_json::from_value(json!({
        "v": 1, "purpose": "source_capture", "origin": record["origin"],
        "server_id": record["installation"]["server_id"], "incarnation": record["installation"]["incarnation"],
        "issuer_id": ISSUER, "issuer_generation": generation,
        "challenge_id": command, "challenge_nonce": proof.strip_prefix("v1.").unwrap(),
        "expires_at": args["expires_at"], "method": "source_capture_register",
        "project_id": PROJECT, "command_id": command, "payload_sha256": Digest::canonical(&args["report"]).unwrap(),
    })).unwrap()
}

pub(crate) fn signature(args: &Value) -> Signature {
    Signature::parse(args["signature"].as_str().unwrap()).unwrap()
}

#[test]
fn source_signer_uses_the_issuer_key_and_current_rotated_generation() {
    let (state, key) = issuer();
    let store = state.open();
    store.rotation.try_lock().unwrap().credentials["issuer_generation"] = json!("3");
    let (command, proof) = admission();
    let report = json!({"task_id": "fixture-task", "attempt_id": "fixture-attempt"});
    let args = store
        .source_signer()
        .unwrap()
        .registration(PROJECT, command, &proof, report.clone())
        .unwrap();
    let envelope = envelope(&state, (command, &proof), &args, "3");
    let signature = signature(&args);
    assert_eq!(args["report"], report);
    key.verify(&envelope, &signature).unwrap();

    let mut stale = envelope.clone();
    stale.issuer_generation = "2".into();
    assert!(key.verify(&stale, &signature).is_err());
    let (_, other_key) = issuer();
    assert!(other_key.verify(&envelope, &signature).is_err());
}

#[test]
fn source_signer_reports_rotation_and_missing_credentials_separately() {
    let (state, _) = issuer();
    let store = state.open();
    let guard = store.rotation.try_lock().unwrap();
    assert_eq!(
        store.source_signer().err().unwrap().to_string(),
        "SOURCE_SIGNER_ROTATING"
    );
    drop(guard);

    store
        .rotation
        .try_lock()
        .unwrap()
        .credentials
        .as_object_mut()
        .unwrap()
        .remove("issuer_generation");
    assert_eq!(
        store.source_signer().err().unwrap().to_string(),
        "SOURCE_SIGNER_CREDENTIALS_MISSING"
    );
}
