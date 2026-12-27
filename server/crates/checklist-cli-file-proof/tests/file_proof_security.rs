use checklist_cli_file_proof::{
    DEFAULT_PROOF_TTL_SECS, EntryKind, HashLimits, HostIdentity, MAX_PROOF_TTL_SECS,
    ProofAdmission, ProofError, ProofRequest, RelinkTarget, RequestBinding, SAVE_METHOD,
    WORKSPACE_PURPOSE, WorkspaceTarget, sign_reference_save, verify_proof_window,
    verify_reference_save, workspace_fingerprint,
};
use checklist_domain::identity::{Attestor, Digest, Envelope, encode_secret};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const CANARY_DIR: &str = "CANARY_SECRET_HOST_WORKSPACE_926";
const NOW: i64 = 1_766_800_000;

struct TempEnv {
    base: PathBuf,
    workspace: PathBuf,
    outside: PathBuf,
    root_ref: Uuid,
    fingerprint: Digest,
    attestor: Attestor,
}

impl TempEnv {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cl926-{tag}-{}",
            Uuid::new_v4().simple()
        ));
        let workspace_raw = base.join(CANARY_DIR);
        let outside_raw = base.join("outside-foreign-926");
        fs::create_dir_all(&workspace_raw).unwrap();
        fs::create_dir_all(&outside_raw).unwrap();
        let workspace = fs::canonicalize(&workspace_raw).unwrap();
        let outside = fs::canonicalize(&outside_raw).unwrap();
        let meta = fs::metadata(&workspace).unwrap();
        let root_ref = Uuid::new_v4();
        let fingerprint = workspace_fingerprint(root_ref, meta.dev(), meta.ino()).unwrap();
        let key = Attestor::generate_key().unwrap();
        let attestor = Attestor::from_pkcs8(&key).unwrap();
        Self {
            base,
            workspace,
            outside,
            root_ref,
            fingerprint,
            attestor,
        }
    }

    fn request(&self, kind: EntryKind) -> ProofRequest {
        let nonce = encode_secret(&[7_u8; 32]);
        ProofRequest {
            host: HostIdentity {
                origin: "https://checklist.example.test".into(),
                server_id: Uuid::from_u128(11),
                incarnation: Uuid::from_u128(22),
                authority_epoch: 3,
                owner_issuer_id: "owner-dev-1".into(),
                owner_generation: 2,
                machine_id: "machine-1".into(),
                machine_generation: 1,
                machine_grant_generation: 1,
            },
            workspace: WorkspaceTarget {
                project_id: "proj-1".into(),
                task_id: "task-1".into(),
                expected_ticket_revision: 4,
                workspace_revision: 5,
                root_ref: self.root_ref,
                root_fingerprint: self.fingerprint,
            },
            admission: ProofAdmission {
                command_id: Uuid::new_v4(),
                token: format!("v1.{nonce}"),
                ttl_secs: DEFAULT_PROOF_TTL_SECS,
            },
            kind,
            relink: None,
            request: Some(RequestBinding {
                request_id: "req-1".into(),
                expected_revision: 1,
                form_revision: 2,
                file_request_id: "file-q-1".into(),
            }),
            local_ref: None,
        }
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn assert_no_host_path(text: &str, env: &TempEnv) {
    assert!(!text.contains(CANARY_DIR), "host dir leaked: {text}");
    assert!(
        !text.contains(&env.workspace.display().to_string()),
        "workspace path leaked: {text}"
    );
    assert!(
        !text.contains(&env.outside.display().to_string()),
        "outside path leaked: {text}"
    );
}

#[test]
fn signs_regular_file_matching_server_owner_workspace_envelope_with_zero_path_leak() {
    let env = TempEnv::new("file");
    let nested = env.workspace.join("sub/nested");
    fs::create_dir_all(&nested).unwrap();
    let target = nested.join("deploy.pub");
    fs::write(&target, b"ssh-ed25519 AAAA-fixture-key\n").unwrap();

    let req = env.request(EntryKind::File);
    let signed = sign_reference_save(
        &env.workspace,
        &target,
        &req,
        &env.attestor,
        NOW,
        HashLimits::default(),
    )
    .unwrap();

    assert_eq!(signed.file.name, "deploy.pub");
    assert_eq!(signed.file.kind, EntryKind::File);
    assert_eq!(signed.file.size, 29);
    assert_eq!(signed.file.sha256, Digest::hash(b"ssh-ed25519 AAAA-fixture-key\n"));
    assert_eq!(signed.machine_proof.expires_at, NOW + DEFAULT_PROOF_TTL_SECS);
    verify_reference_save(&signed, &req, &env.attestor.public_key(), NOW).unwrap();

    // Independently rebuild the exact server envelope via JSON matching workspace_files/proof.rs.
    let nonce = req.admission.token.strip_prefix("v1.").unwrap();
    let payload_sha256 = Digest::canonical(&(
        "checklist-owner-workspace-v1",
        &req.host.owner_issuer_id,
        req.host.owner_generation,
        req.host.authority_epoch,
        req.host.machine_grant_generation,
        env.fingerprint,
        &signed.unsigned_args,
    ))
    .unwrap();
    let server_envelope: Envelope = serde_json::from_value(json!({
        "v": 1,
        "purpose": WORKSPACE_PURPOSE,
        "server_id": req.host.server_id,
        "incarnation": req.host.incarnation,
        "origin": req.host.origin,
        "issuer_id": req.host.machine_id,
        "issuer_generation": req.host.machine_generation.to_string(),
        "challenge_id": req.admission.command_id,
        "challenge_nonce": nonce,
        "expires_at": signed.machine_proof.expires_at.to_string(),
        "method": SAVE_METHOD,
        "project_id": req.workspace.project_id,
        "command_id": req.admission.command_id,
        "payload_sha256": payload_sha256,
    }))
    .unwrap();
    env.attestor
        .public_key()
        .verify(&server_envelope, &signed.machine_proof.signature)
        .unwrap();

    let body = signed.command_args(&req.workspace.project_id).unwrap();
    let serialized = serde_json::to_string(&body).unwrap();
    assert_no_host_path(&serialized, &env);
    assert!(!serialized.contains("sub/nested"));
}

#[test]
fn signs_directory_deterministically_and_detects_nested_content_changes() {
    let env = TempEnv::new("dir");
    let folder = env.workspace.join("assets");
    fs::create_dir_all(folder.join("icons")).unwrap();
    fs::write(folder.join("a.txt"), b"alpha").unwrap();
    fs::write(folder.join("icons/b.txt"), b"beta").unwrap();

    let req = env.request(EntryKind::Directory);
    let first = sign_reference_save(
        &env.workspace,
        &folder,
        &req,
        &env.attestor,
        NOW,
        HashLimits::default(),
    )
    .unwrap();
    assert_eq!(first.file.kind, EntryKind::Directory);
    assert_eq!(first.file.name, "assets");
    assert_eq!(first.file.size, 9);
    verify_reference_save(&first, &req, &env.attestor.public_key(), NOW).unwrap();
    assert_no_host_path(&serde_json::to_string(&first).unwrap(), &env);

    // Mutating one nested file changes the canonical directory digest.
    fs::write(folder.join("icons/b.txt"), b"beta-updated").unwrap();
    let second = sign_reference_save(
        &env.workspace,
        &folder,
        &req,
        &env.attestor,
        NOW,
        HashLimits::default(),
    )
    .unwrap();
    assert_ne!(first.file.sha256, second.file.sha256);
    assert_eq!(second.file.size, 17);

    // Directory without request binding is refused (matching server input::Save).
    let mut no_request = env.request(EntryKind::Directory);
    no_request.request = None;
    let err = sign_reference_save(
        &env.workspace,
        &folder,
        &no_request,
        &env.attestor,
        NOW,
        HashLimits::default(),
    )
    .err()
    .unwrap();
    assert_eq!(err.code(), "INVALID_PROOF_REQUEST");
}

#[test]
fn binds_relink_expected_revision_and_refuses_tampering() {
    let env = TempEnv::new("relink");
    let target = env.workspace.join("moved-report.pdf");
    fs::write(&target, b"%PDF-1.7 fixture").unwrap();

    let mut req = env.request(EntryKind::File);
    req.relink = Some(RelinkTarget {
        attachment_id: "att-42".into(),
        expected_revision: 3,
    });
    let mut signed = sign_reference_save(
        &env.workspace,
        &target,
        &req,
        &env.attestor,
        NOW,
        HashLimits::default(),
    )
    .unwrap();
    assert_eq!(signed.unsigned_args["attachment_id"], json!("att-42"));
    assert_eq!(signed.unsigned_args["expected_revision"], json!(3));
    verify_reference_save(&signed, &req, &env.attestor.public_key(), NOW).unwrap();

    // Tampering expected_revision breaks verification.
    let mut stale_req = req.clone();
    stale_req.relink.as_mut().unwrap().expected_revision = 4;
    assert!(verify_reference_save(&signed, &stale_req, &env.attestor.public_key(), NOW).is_err());

    // Tampering file digest breaks verification.
    signed.file.sha256 = Digest::hash(b"different");
    assert!(verify_reference_save(&signed, &req, &env.attestor.public_key(), NOW).is_err());
}

fn assert_sign_err(env: &TempEnv, root: &Path, target: &Path, req: &ProofRequest, expected: ProofError) {
    let err = sign_reference_save(root, target, req, &env.attestor, NOW, HashLimits::default())
        .err()
        .unwrap();
    assert_eq!(err, expected, "path {target:?}");
    assert_no_host_path(&err.to_string(), env);
}

#[test]
fn refuses_foreign_paths_sibling_prefixes_dotdot_and_symlink_escapes() {
    let env = TempEnv::new("escape");
    let secret = env.outside.join("secret.txt");
    fs::write(&secret, b"top-secret").unwrap();

    // Sibling prefix trap: /base/CANARY_SECRET_HOST_WORKSPACE_926-evil/secret.txt
    let sibling = env.base.join(format!("{CANARY_DIR}-evil"));
    fs::create_dir_all(&sibling).unwrap();
    let sibling_file = sibling.join("secret.txt");
    fs::write(&sibling_file, b"sibling").unwrap();

    let link_file = env.workspace.join("escape-link.txt");
    symlink(&secret, &link_file).unwrap();
    let link_dir = env.workspace.join("escape-dir");
    symlink(&env.outside, &link_dir).unwrap();
    let folder_with_link = env.workspace.join("folder-with-escape");
    fs::create_dir_all(&folder_with_link).unwrap();
    symlink(&secret, folder_with_link.join("nested-link.txt")).unwrap();

    let req_file = env.request(EntryKind::File);
    for (bad, expected) in [
        (secret.as_path(), ProofError::OutsideWorkspace),
        (sibling_file.as_path(), ProofError::OutsideWorkspace),
        (Path::new("../outside-foreign-926/secret.txt"), ProofError::OutsideWorkspace),
        (link_file.as_path(), ProofError::SymlinkEscape),
        (link_dir.join("secret.txt").as_path(), ProofError::SymlinkEscape),
    ] {
        assert_sign_err(&env, &env.workspace, bad, &req_file, expected);
    }

    let req_dir = env.request(EntryKind::Directory);
    assert_sign_err(&env, &env.workspace, &folder_with_link, &req_dir, ProofError::SymlinkEscape);

    let root_link = env.base.join("root-symlink");
    symlink(&env.workspace, &root_link).unwrap();
    fs::write(env.workspace.join("ok.txt"), b"ok").unwrap();
    assert_sign_err(&env, &root_link, Path::new("ok.txt"), &req_file, ProofError::RootMismatch);
}

#[test]
fn refuses_missing_moved_hardlinked_wrong_kind_and_wrong_root_fingerprint() {
    let env = TempEnv::new("integrity");
    let req_file = env.request(EntryKind::File);

    let missing = env.workspace.join("moved-away.txt");
    assert_sign_err(&env, &env.workspace, &missing, &req_file, ProofError::Missing);

    let original = env.workspace.join("hard-a.txt");
    let alias = env.workspace.join("hard-b.txt");
    fs::write(&original, b"shared").unwrap();
    fs::hard_link(&original, &alias).unwrap();
    assert_sign_err(&env, &env.workspace, &original, &req_file, ProofError::UnsupportedKind);

    let sub = env.workspace.join("only-a-dir");
    fs::create_dir_all(&sub).unwrap();
    assert_sign_err(&env, &env.workspace, &sub, &req_file, ProofError::UnsupportedKind);

    let good = env.workspace.join("real.txt");
    fs::write(&good, b"real").unwrap();
    let mut wrong_root = env.request(EntryKind::File);
    wrong_root.workspace.root_fingerprint = Digest::hash(b"wrong-root");
    assert_sign_err(&env, &env.workspace, &good, &wrong_root, ProofError::RootMismatch);
}

#[test]
fn enforces_strict_60_second_proof_expiry_at_signing_and_verification() {
    let env = TempEnv::new("expiry");
    let target = env.workspace.join("note.txt");
    fs::write(&target, b"hello").unwrap();

    for bad_ttl in [-10, 0, MAX_PROOF_TTL_SECS + 1, 300] {
        let mut req = env.request(EntryKind::File);
        req.admission.ttl_secs = bad_ttl;
        let err = sign_reference_save(
            &env.workspace,
            &target,
            &req,
            &env.attestor,
            NOW,
            HashLimits::default(),
        )
        .err()
        .unwrap();
        assert_eq!(err, ProofError::Expired, "ttl {bad_ttl}");
    }

    for good_ttl in [1, DEFAULT_PROOF_TTL_SECS, MAX_PROOF_TTL_SECS] {
        let mut req = env.request(EntryKind::File);
        req.admission.ttl_secs = good_ttl;
        let signed = sign_reference_save(
            &env.workspace,
            &target,
            &req,
            &env.attestor,
            NOW,
            HashLimits::default(),
        )
        .unwrap();
        verify_reference_save(&signed, &req, &env.attestor.public_key(), NOW).unwrap();
        // Exact expiry boundary (0s left) and past expiry must fail.
        assert_eq!(
            verify_reference_save(
                &signed,
                &req,
                &env.attestor.public_key(),
                signed.machine_proof.expires_at
            ),
            Err(ProofError::Expired)
        );
        assert_eq!(
            verify_reference_save(
                &signed,
                &req,
                &env.attestor.public_key(),
                signed.machine_proof.expires_at + 1
            ),
            Err(ProofError::Expired)
        );
        // Clock skew > 60s ahead must fail.
        assert_eq!(
            verify_proof_window(signed.machine_proof.expires_at - 61, signed.machine_proof.expires_at),
            Err(ProofError::Expired)
        );
    }
}
