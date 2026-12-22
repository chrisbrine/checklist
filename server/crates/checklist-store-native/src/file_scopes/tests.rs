use super::*;
use checklist_domain::{
    authority::{FileScopeBinding, FileScopeReport},
    identity::{Attestor, Digest, Signature, encode_secret},
};
use serde_json::json;

struct TestFixture {
    key: Attestor,
    binding: Binding,
    command: String,
    nonce: String,
    origin: Origin,
}

impl TestFixture {
    fn new() -> Self {
        let keyfile = Attestor::generate_key().unwrap();
        let key = Attestor::from_pkcs8(&keyfile).unwrap();
        let binding = Binding {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
            now: OffsetDateTime::UNIX_EPOCH,
            machine: "machine".into(),
            machine_generation: 1,
            workspace_revision: 2,
            key: key.public_key().as_bytes().to_vec(),
        };
        Self {
            key,
            binding,
            command: Uuid::new_v4().to_string(),
            nonce: format!("v1.{}", encode_secret(&[7; 32])),
            origin: Origin::parse("https://test.example").unwrap(),
        }
    }

    fn request<'a>(&'a self, method: &'static str, args: &'a Value) -> Request<'a> {
        Request {
            project: "project",
            method,
            args,
            admission: (&self.command, Some(&self.nonce)),
            origin: &self.origin,
            proof: &Value::Null,
        }
    }
}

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
    let mut fixture = TestFixture::new();
    let args = json!({"task_id":"ticket","file_scopes":[{"path":"app.rs","access":"write"}]});
    let authenticates = |fixture: &TestFixture, generation, actual| {
        let proof = signed(
            &fixture.binding,
            fixture.request("work_claim", &args),
            &fixture.key,
        );
        fixture
            .binding
            .authenticate(
                subject(generation),
                fixture.request("work_claim", actual),
                proof,
                vec![vec![Access::Write]],
            )
            .map(|_| ())
    };
    assert!(authenticates(&fixture, 3, &args).is_ok());
    assert_eq!(
        authenticates(&fixture, 4, &args),
        Err("file_scope_proof_invalid")
    );

    let mut changed = args.clone();
    changed["task_id"] = json!("other-ticket");
    assert_eq!(
        authenticates(&fixture, 3, &changed),
        Err("file_scope_proof_invalid")
    );
    assert_expiry_rules(&mut fixture, &args);
}

fn assert_expiry_rules(fixture: &mut TestFixture, args: &Value) {
    let check = |fixture: &TestFixture, proof| {
        fixture
            .binding
            .authenticate(
                subject(3),
                fixture.request("work_claim", args),
                proof,
                vec![vec![Access::Write]],
            )
            .map(|_| ())
    };
    let fresh = |fixture: &TestFixture| {
        signed(
            &fixture.binding,
            fixture.request("work_claim", args),
            &fixture.key,
        )
    };
    let proof = fresh(fixture);
    let mut forged = fresh(fixture);
    forged.signature = Signature::parse(&encode_secret(&[9; 64])).unwrap();
    fixture.binding.now += Duration::seconds(35);
    assert_eq!(check(fixture, proof), Err("file_scope_proof_expired"));
    assert_eq!(check(fixture, forged), Err("file_scope_proof_invalid"));
    fixture.binding.now = OffsetDateTime::UNIX_EPOCH - Duration::seconds(40);
    let far_future = fresh(fixture);
    assert_eq!(check(fixture, far_future), Err("file_scope_proof_invalid"));
}

fn subject(generation: i64) -> FileScopeSubject<'static> {
    FileScopeSubject {
        audience: Audience::Agent,
        id: "session",
        generation,
    }
}

fn signed(binding: &Binding, request: Request<'_>, key: &Attestor) -> SignedFileScopes {
    signed_files(
        binding,
        request,
        key,
        vec![FileScope {
            storage_id: "fleet-ext4-0000000000000001".into(),
            canonical_path: "/repo/app.rs".into(),
            declared_path: "/repo/app.rs".into(),
            access: Access::Write,
        }],
    )
}

fn signed_files(
    binding: &Binding,
    request: Request<'_>,
    key: &Attestor,
    files: Vec<FileScope>,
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
            storage: files[0].storage_id.clone(),
            files,
        },
        expires_at: "1970-01-01T00:00:30Z".into(),
        signature: Signature::parse(&encode_secret(&[0; 64])).unwrap(),
    };
    let envelope = binding.envelope(&request, &proof).unwrap();
    proof.signature = key.sign_canonical(&envelope).unwrap();
    proof
}

#[test]
fn portable_storage_is_checked_in_signed_proofs() {
    let fixture = TestFixture::new();
    let args = json!({"file_scopes":[{"path":"app.rs","access":"write"}]});
    let request = || fixture.request("work_claim", &args);
    let groups = vec![vec![Access::Write]];
    let proof = signed_files(
        &fixture.binding,
        request(),
        &fixture.key,
        vec![FileScope {
            storage_id: checklist_domain::authority::filesystem_storage_id(b"fixture"),
            canonical_path: "/repo/app.rs".into(),
            declared_path: "/repo/app.rs".into(),
            access: Access::Write,
        }],
    );
    assert!(matches(&groups, &proof));
    assert!(
        fixture
            .binding
            .authenticate(subject(3), request(), proof, groups)
            .is_ok()
    );
}

#[test]
fn handoff_and_child_accept_methods_are_supported_and_bind_offer_arguments() {
    let fixture = TestFixture::new();
    let handoff_args = json!({"offer_id": "offer-1"});
    let handoff_other = json!({"offer_id": "offer-2"});
    let child_args = json!({"delegation_id": "deleg-1"});
    let child_other = json!({"delegation_id": "deleg-2"});
    assert!(
        fixture
            .request("work_handoff_accept", &handoff_args)
            .supported()
    );
    assert!(
        fixture
            .request("work_child_accept", &child_args)
            .supported()
    );
    assert!(!fixture.request("work_release", &handoff_args).supported());
    assert_transfer_method_binds(
        &fixture,
        "work_handoff_accept",
        &handoff_args,
        &handoff_other,
    );
    assert_transfer_method_binds(&fixture, "work_child_accept", &child_args, &child_other);
}

fn assert_transfer_method_binds(
    fixture: &TestFixture,
    method: &'static str,
    args: &Value,
    other: &Value,
) {
    let groups = vec![vec![Access::Write]];
    let sign = |files| {
        signed_files(
            &fixture.binding,
            fixture.request(method, args),
            &fixture.key,
            files,
        )
    };
    let auth = |req_args, proof| {
        fixture
            .binding
            .authenticate(
                subject(3),
                fixture.request(method, req_args),
                proof,
                groups.clone(),
            )
            .map(|_| ())
    };
    let ok_proof = signed(
        &fixture.binding,
        fixture.request(method, args),
        &fixture.key,
    );
    assert!(matches(&groups, &ok_proof));
    assert!(!matches(&[vec![Access::Read]], &ok_proof));
    assert!(auth(args, ok_proof).is_ok());

    let tampered = signed(
        &fixture.binding,
        fixture.request(method, args),
        &fixture.key,
    );
    assert_eq!(auth(other, tampered), Err("file_scope_proof_invalid"));

    let escaped = sign(vec![FileScope {
        storage_id: "fleet-ext4-0000000000000001".into(),
        canonical_path: "/repo-escape/app.rs".into(),
        declared_path: "/repo/app.rs".into(),
        access: Access::Write,
    }]);
    assert_eq!(auth(args, escaped), Err("file_scope_proof_invalid"));
}

#[test]
fn transfer_scope_parsers_preserve_order_and_reject_invalid_values() {
    assert_eq!(batch::parse_access("read"), Some(Access::Read));
    assert_eq!(batch::parse_access("write"), Some(Access::Write));
    assert_eq!(batch::parse_access("reserve"), None);
    let stored = json!({
        "files": [
            {"storage_id": "fleet-ext4-0000000000000001", "canonical_key": "/repo/a.rs", "declared_path": "/repo/a.rs", "access": "read"},
            {"storage_id": "fleet-ext4-0000000000000001", "canonical_key": "/repo/b.rs", "declared_path": "/repo/b.rs", "access": "write"}
        ],
        "lanes": []
    });
    assert_eq!(
        batch::parse_delegated_files(stored),
        Some(vec![
            RequestedFile {
                path: "/repo/a.rs".into(),
                access: Access::Read,
            },
            RequestedFile {
                path: "/repo/b.rs".into(),
                access: Access::Write,
            },
        ])
    );
    assert_eq!(
        batch::parse_delegated_files(json!({"files": [], "lanes": []})),
        Some(Vec::new())
    );
    assert_eq!(batch::parse_delegated_files(json!("bad")), None);
}
