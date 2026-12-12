use super::*;
use checklist_domain::{
    authority::{FileScopeBinding, FileScopeReport},
    identity::{Digest, Signature, encode_secret},
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde_json::json;

#[test]
fn file_scope_legacy_shape_refuses_only_in_fresh_execution() {
    let legacy = json!({"file_scopes":[{"root_id":"primary","path":"src","access":"read"}]});
    assert!(matches!(
        validate_fresh_file_scopes(&legacy),
        Err(ReadError::Rule("INVALID_INPUT", _))
    ));
    let current = json!({"file_scopes":[{"path":"src","access":"read"}]});
    assert!(validate_fresh_file_scopes(&current).is_ok());
}

#[test]
fn file_scope_signature_binds_live_session_revision_and_exact_arguments() {
    let random = SystemRandom::new();
    let keyfile = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, keyfile.as_ref(), &random)
        .unwrap();
    let mut binding = Binding {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
        now: OffsetDateTime::UNIX_EPOCH,
        machine: "machine".into(),
        machine_generation: 1,
        workspace_revision: 2,
        key: key.public_key().as_ref().to_vec(),
    };
    let command = Uuid::new_v4().to_string();
    let nonce = format!("v1.{}", encode_secret(&[7; 32]));
    let origin = Origin::parse("https://test.example").unwrap();
    let args = json!({"task_id":"ticket","file_scopes":[{"path":"app.rs","access":"write"}]});
    let request = |args| Request {
        project: "project",
        method: "work_claim",
        args,
        admission: (&command, Some(&nonce)),
        origin: &origin,
        proof: &Value::Null,
    };
    let authenticates = |binding: &Binding, generation, actual| {
        let proof = signed(binding, request(&args), &key, &random);
        binding
            .authenticate(
                &subject(generation),
                request(actual),
                proof,
                vec![vec![Access::Write]],
            )
            .map(|_| ())
    };
    assert!(authenticates(&binding, 3, &args).is_ok());
    assert_eq!(
        authenticates(&binding, 4, &args),
        Err("file_scope_proof_invalid")
    );

    let mut changed = args.clone();
    changed["task_id"] = json!("other-ticket");
    assert_eq!(
        authenticates(&binding, 3, &changed),
        Err("file_scope_proof_invalid")
    );
    assert_expiry_rules(&mut binding, &request(&args), &key, &random);
}

fn assert_expiry_rules(
    binding: &mut Binding,
    req: &Request<'_>,
    key: &EcdsaKeyPair,
    random: &SystemRandom,
) {
    let check = |binding: &Binding, proof| {
        let req = Request {
            project: req.project,
            method: req.method,
            args: req.args,
            admission: req.admission,
            origin: req.origin,
            proof: req.proof,
        };
        binding
            .authenticate(&subject(3), req, proof, vec![vec![Access::Write]])
            .map(|_| ())
    };
    let fresh = |binding: &Binding| {
        let req = Request {
            project: req.project,
            method: req.method,
            args: req.args,
            admission: req.admission,
            origin: req.origin,
            proof: req.proof,
        };
        signed(binding, req, key, random)
    };
    let proof = fresh(binding);
    let mut forged = fresh(binding);
    forged.signature = Signature::parse(&encode_secret(&[9; 64])).unwrap();
    binding.now += Duration::seconds(35);
    assert_eq!(check(binding, proof), Err("file_scope_proof_expired"));
    assert_eq!(check(binding, forged), Err("file_scope_proof_invalid"));
    binding.now = OffsetDateTime::UNIX_EPOCH - Duration::seconds(40);
    let far_future = fresh(binding);
    assert_eq!(check(binding, far_future), Err("file_scope_proof_invalid"));
}

fn subject(generation: i64) -> CredentialIdentity {
    CredentialIdentity {
        audience: Audience::Agent,
        id: "session".into(),
        principal: "session".into(),
        generation,
        epoch: 1,
    }
}

fn signed(
    binding: &Binding,
    request: Request<'_>,
    key: &EcdsaKeyPair,
    random: &SystemRandom,
) -> SignedFileScopes {
    let mut proof = SignedFileScopes {
        report: FileScopeReport {
            binding: FileScopeBinding {
                session_id: "session".into(),
                session_generation: 3,
                workspace_id: "workspace".into(),
                workspace_revision: 2,
                root_fingerprint: Digest::hash(b"root"),
            },
            root: "/repo".into(),
            storage: "fleet-ext4-0000000000000001".into(),
            files: vec![FileScope {
                storage_id: "fleet-ext4-0000000000000001".into(),
                canonical_path: "/repo/app.rs".into(),
                declared_path: "/repo/app.rs".into(),
                access: Access::Write,
            }],
        },
        expires_at: "1970-01-01T00:00:30Z".into(),
        signature: Signature::parse(&encode_secret(&[0; 64])).unwrap(),
    };
    let bytes = binding
        .envelope(&request, &proof)
        .unwrap()
        .message()
        .unwrap();
    proof.signature =
        Signature::parse(&encode_secret(key.sign(random, &bytes).unwrap().as_ref())).unwrap();
    proof
}
