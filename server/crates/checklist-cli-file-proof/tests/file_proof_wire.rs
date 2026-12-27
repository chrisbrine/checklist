use checklist_cli_file_proof::{
    DEFAULT_PROOF_TTL_SECS, EnrolledWorkspace, EntryKind, HashLimits, HostProofContext,
    MAX_PROOF_TTL_SECS, RequestBinding, handle_wire_frame,
    wire::{WireSignReply, WireSignRequest},
    workspace_fingerprint,
};
use checklist_domain::identity::{Attestor, encode_secret};
use std::{fs, os::unix::fs::MetadataExt, path::Path};
use uuid::Uuid;

const WIRE_CANARY: &str = "CANARY_WIRE_HOST_ROOT_926";
const NOW: i64 = 1_766_800_000;

fn build_wire_request(
    workspace: &EnrolledWorkspace,
    ctx: &HostProofContext<'_>,
    target: &Path,
) -> WireSignRequest {
    let nonce = encode_secret(&[9_u8; 32]);
    WireSignRequest {
        origin: ctx.origin.into(),
        server_id: ctx.server_id,
        incarnation: ctx.incarnation,
        authority_epoch: 5,
        project_id: "proj-1".into(),
        task_id: "task-1".into(),
        expected_ticket_revision: 1,
        workspace_revision: 2,
        root_ref: workspace.root_ref,
        root_fingerprint: workspace.root_fingerprint,
        owner_issuer_id: "owner-1".into(),
        owner_generation: 2,
        machine_id: "mac-1".into(),
        machine_generation: 3,
        machine_grant_generation: 4,
        command_id: Uuid::new_v4(),
        admission: format!("v1.{nonce}"),
        ttl_secs: DEFAULT_PROOF_TTL_SECS,
        kind: EntryKind::File,
        target_path: target.to_str().unwrap().into(),
        relink: None,
        request: Some(RequestBinding {
            request_id: "req-1".into(),
            expected_revision: 1,
            form_revision: 1,
            file_request_id: "f1".into(),
        }),
        local_ref: None,
    }
}

#[test]
fn wire_dispatcher_signs_inside_enrolled_root_and_refuses_foreign_or_expired() {
    let base = std::env::temp_dir().join(format!("cl926-wire-{}", Uuid::new_v4().simple()));
    let root_raw = base.join(WIRE_CANARY);
    fs::create_dir_all(root_raw.join("notes")).unwrap();
    let root = fs::canonicalize(&root_raw).unwrap();
    let target = root.join("notes/report.txt");
    fs::write(&target, b"owner local file").unwrap();

    let meta = fs::metadata(&root).unwrap();
    let root_ref = Uuid::new_v4();
    let fingerprint = workspace_fingerprint(root_ref, meta.dev(), meta.ino()).unwrap();
    let attestor = Attestor::from_pkcs8(&Attestor::generate_key().unwrap()).unwrap();
    let workspaces = [EnrolledWorkspace {
        project_id: Some("proj-1".into()),
        workspace_path: root.clone(),
        root_ref,
        root_fingerprint: fingerprint,
    }];
    let ctx = HostProofContext {
        origin: "https://checklist.example.test",
        server_id: Uuid::from_u128(1),
        incarnation: Uuid::from_u128(2),
        machine_id: "mac-1",
        machine_generation: 3,
        attestor: &attestor,
        workspaces: &workspaces,
        now_secs: NOW,
        limits: HashLimits::default(),
    };
    let wire = build_wire_request(&workspaces[0], &ctx, &target);

    let WireSignReply::Ok(signed) = handle_wire_frame(&serde_json::to_vec(&wire).unwrap(), &ctx)
    else {
        panic!("expected ok wire reply");
    };
    let json_reply = serde_json::to_string(&signed).unwrap();
    assert_eq!(signed.file.name, "report.txt");
    assert!(!json_reply.contains(WIRE_CANARY));
    assert!(!json_reply.contains(&root.display().to_string()));

    let mut expired = wire.clone();
    expired.ttl_secs = MAX_PROOF_TTL_SECS + 1;
    let WireSignReply::Err(err) = handle_wire_frame(&serde_json::to_vec(&expired).unwrap(), &ctx)
    else {
        panic!("expected expired wire refusal");
    };
    assert_eq!(err.code, "PROOF_EXPIRED");

    let mut wrong_project = wire;
    wrong_project.project_id = "foreign-proj".into();
    let WireSignReply::Err(err) =
        handle_wire_frame(&serde_json::to_vec(&wrong_project).unwrap(), &ctx)
    else {
        panic!("expected foreign project refusal");
    };
    assert_eq!(err.code, "WORKSPACE_ROOT_MISMATCH");

    let _ = fs::remove_dir_all(&base);
}
