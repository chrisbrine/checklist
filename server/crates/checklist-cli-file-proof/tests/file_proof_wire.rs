mod common;

use checklist_cli_file_proof::{
    DEFAULT_PROOF_TTL_SECS, EnrolledWorkspace, EntryKind, HashLimits, HostIdentityExpected,
    MAX_PROOF_TTL_SECS, ProofError, RequestBinding, finalize_wire_reply,
    helper::{HelperHashRequest, decode_reply, execute_request},
    parse_host_workspaces, prepare_wire_request,
    wire::{WireError, WireSignReply, WireSignRequest},
};
use checklist_domain::identity::{Attestor, Digest, encode_secret};
use common::WorkspaceEnv;
use serde_json::json;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const WIRE_CANARY: &str = "CANARY_WIRE_HOST_ROOT_926";
const NOW: i64 = 1_766_800_000;
const ORIGIN: &str = "https://checklist.example.test";
const TEST_ACCOUNT: (u32, u32) = (501, 20);

struct HostProofContext<'a> {
    origin: &'a str,
    server_id: Uuid,
    incarnation: Uuid,
    machine_id: &'a str,
    machine_generation: i64,
    attestor: &'a Attestor,
    workspaces: &'a [EnrolledWorkspace],
    now_secs: i64,
    limits: HashLimits,
}

fn dispatch_separated(frame: &[u8], ctx: &HostProofContext<'_>) -> WireSignReply {
    let run = || {
        let expected = HostIdentityExpected {
            origin: ctx.origin,
            server_id: ctx.server_id,
            incarnation: ctx.incarnation,
            machine_id: ctx.machine_id,
            machine_generation: ctx.machine_generation,
        };
        let (target_path, req, workspace) = prepare_wire_request(frame, &expected, ctx.workspaces)?;
        let helper_req = HelperHashRequest {
            account: TEST_ACCOUNT,
            workspace_root: workspace.workspace_path.clone(),
            root_ref: req.workspace.root_ref,
            root_fingerprint: req.workspace.root_fingerprint,
            target_path,
            kind: req.kind,
            limits: ctx.limits,
        };
        let reply = execute_request(&helper_req, [TEST_ACCOUNT, TEST_ACCOUNT]);
        let bytes = serde_json::to_vec(&reply).map_err(|_| ProofError::Signing)?;
        let hashed = decode_reply(&bytes)?;
        finalize_wire_reply(
            hashed,
            &req,
            &workspace.workspace_path,
            ctx.attestor,
            ctx.now_secs,
        )
    };
    match run() {
        Ok(signed) => WireSignReply::Ok(Box::new(signed)),
        Err(error) => WireSignReply::Err(WireError::from(error)),
    }
}

struct WireFixture {
    env: WorkspaceEnv,
    target: PathBuf,
}

impl WireFixture {
    fn new(tag: &str) -> Self {
        let env = WorkspaceEnv::new(tag, WIRE_CANARY);
        let req = env.request(EntryKind::File);
        fs::create_dir_all(env.workspace.join("notes")).unwrap();
        let target = env.workspace.join("notes/report.txt");
        fs::write(&target, b"owner local file").unwrap();
        let _ = common::sign_entry(
            &env.workspace,
            &target,
            &req,
            &env.attestor,
            NOW,
            HashLimits::default(),
        );
        Self { env, target }
    }

    fn workspace(&self, project_id: &str) -> EnrolledWorkspace {
        EnrolledWorkspace {
            project_id: project_id.into(),
            workspace_path: self.env.workspace.clone(),
            root_ref: self.env.root_ref,
            root_fingerprint: self.env.fingerprint,
        }
    }

    fn context<'a>(&'a self, workspaces: &'a [EnrolledWorkspace]) -> HostProofContext<'a> {
        HostProofContext {
            origin: ORIGIN,
            server_id: Uuid::from_u128(1),
            incarnation: Uuid::from_u128(2),
            machine_id: "mac-1",
            machine_generation: 3,
            attestor: &self.env.attestor,
            workspaces,
            now_secs: NOW,
            limits: HashLimits::default(),
        }
    }
}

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
        project_id: workspace.project_id.clone(),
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
    let f = WireFixture::new("wire");
    let workspaces = [f.workspace("proj-1")];
    let ctx = f.context(&workspaces);
    let wire = build_wire_request(&workspaces[0], &ctx, &f.target);

    let WireSignReply::Ok(signed) = dispatch_separated(&serde_json::to_vec(&wire).unwrap(), &ctx)
    else {
        panic!("expected ok wire reply");
    };
    let json_reply = serde_json::to_string(&signed).unwrap();
    assert_eq!(signed.file.name, "report.txt");
    assert!(!json_reply.contains(WIRE_CANARY));
    assert!(!json_reply.contains(&f.env.workspace.display().to_string()));
    assert!(!json_reply.contains(&f.env.outside.display().to_string()));

    let mut expired = wire.clone();
    expired.ttl_secs = MAX_PROOF_TTL_SECS + 1;
    let WireSignReply::Err(err) = dispatch_separated(&serde_json::to_vec(&expired).unwrap(), &ctx)
    else {
        panic!("expected expired wire refusal");
    };
    assert_eq!(err.code, "PROOF_EXPIRED");

    let mut wrong_project = wire;
    wrong_project.project_id = "foreign-proj".into();
    let WireSignReply::Err(err) =
        dispatch_separated(&serde_json::to_vec(&wrong_project).unwrap(), &ctx)
    else {
        panic!("expected foreign project refusal");
    };
    assert_eq!(err.code, "WORKSPACE_ROOT_MISMATCH");
}

#[test]
fn deduplicates_multi_provider_grants_and_blocks_wildcard_project_id() {
    let f = WireFixture::new("grants");
    let mac_prefixed = format!("mac-{}-{}", "a".repeat(40), f.env.root_ref);
    let config_json = serde_json::to_vec(&json!({
        "origin": ORIGIN,
        "installation": {"server_id": Uuid::from_u128(1), "incarnation": Uuid::from_u128(2)},
        "project_id": "proj-1",
        "grants": [
            {"uid": 501, "gid": 20, "workspace_path": f.env.workspace, "root_ref": f.env.root_ref.to_string(), "root_fingerprint": f.env.fingerprint},
            {"uid": 501, "gid": 20, "workspace_path": f.env.workspace, "root_ref": f.env.root_ref.to_string(), "root_fingerprint": f.env.fingerprint},
            {"uid": 501, "gid": 20, "workspace_path": f.env.workspace, "root_ref": mac_prefixed, "root_fingerprint": f.env.fingerprint},
            {"uid": 502, "gid": 20, "workspace_path": "/other/account", "root_ref": f.env.root_ref.to_string(), "root_fingerprint": f.env.fingerprint},
        ]
    }))
    .unwrap();
    let owner_json = serde_json::to_vec(&json!([
        {"uid": 501, "gid": 20, "project_id": "proj-1", "workspace_path": f.env.workspace, "root_ref": f.env.root_ref, "root_fingerprint": f.env.fingerprint}
    ]))
    .unwrap();

    let workspaces =
        parse_host_workspaces(Some(&owner_json), &config_json, ORIGIN, (501, 20)).unwrap();
    assert_eq!(workspaces.len(), 1);
    let ctx = f.context(&workspaces);
    let wire = build_wire_request(&workspaces[0], &ctx, &f.target);
    assert!(matches!(
        dispatch_separated(&serde_json::to_vec(&wire).unwrap(), &ctx),
        WireSignReply::Ok(_)
    ));

    let wildcard_config = serde_json::to_vec(&json!({
        "origin": ORIGIN,
        "installation": {"server_id": Uuid::from_u128(1), "incarnation": Uuid::from_u128(2)},
        "project_id": null,
        "grants": [{"uid": 501, "gid": 20, "workspace_path": f.env.workspace, "root_ref": f.env.root_ref.to_string(), "root_fingerprint": f.env.fingerprint}]
    }))
    .unwrap();
    let unscoped = parse_host_workspaces(None, &wildcard_config, ORIGIN, (501, 20)).unwrap();
    assert!(unscoped.is_empty());
    let unscoped_ctx = f.context(&unscoped);
    let WireSignReply::Err(err) =
        dispatch_separated(&serde_json::to_vec(&wire).unwrap(), &unscoped_ctx)
    else {
        panic!("expected unscoped project_id:null to be refused");
    };
    assert_eq!(err.code, "WORKSPACE_ROOT_MISMATCH");
}

#[test]
fn refuses_conflicting_workspace_paths_for_same_root_ref() {
    let f = WireFixture::new("conflict");
    let conflicting = [
        f.workspace("proj-1"),
        EnrolledWorkspace {
            project_id: "proj-1".into(),
            workspace_path: f.env.base.join("different-folder"),
            root_ref: f.env.root_ref,
            root_fingerprint: f.env.fingerprint,
        },
    ];
    let conflict_ctx = f.context(&conflicting);
    let wire = build_wire_request(&conflicting[0], &conflict_ctx, &f.target);
    let WireSignReply::Err(err) =
        dispatch_separated(&serde_json::to_vec(&wire).unwrap(), &conflict_ctx)
    else {
        panic!("expected conflicting workspace_path refusal");
    };
    assert_eq!(err.code, "WORKSPACE_ROOT_MISMATCH");
}

#[test]
fn unprivileged_helper_refuses_root_mismatched_account_and_unreadable_files() {
    let f = WireFixture::new("helper");
    let mut req = HelperHashRequest {
        account: (501, 20),
        workspace_root: f.env.workspace.clone(),
        root_ref: f.env.root_ref,
        root_fingerprint: f.env.fingerprint,
        target_path: f.target.to_str().unwrap().into(),
        kind: EntryKind::File,
        limits: HashLimits::default(),
    };

    // Refuses root or mismatched effective credentials.
    for bad_ids in [
        [(0, 0), (0, 0)],
        [(501, 20), (0, 0)],
        [(502, 20), (502, 20)],
    ] {
        let reply = execute_request(&req, bad_ids);
        let bytes = serde_json::to_vec(&reply).unwrap();
        assert_eq!(decode_reply(&bytes), Err(ProofError::OutsideWorkspace));
    }
    req.account = (0, 20);
    assert_eq!(
        decode_reply(&serde_json::to_vec(&execute_request(&req, [(0, 20), (0, 20)])).unwrap()),
        Err(ProofError::OutsideWorkspace)
    );

    // Succeeds when credentials match non-root account and returns path-free metadata.
    req.account = (501, 20);
    let ok_bytes = serde_json::to_vec(&execute_request(&req, [(501, 20), (501, 20)])).unwrap();
    let ok_str = String::from_utf8(ok_bytes.clone()).unwrap();
    assert!(!ok_str.contains(WIRE_CANARY));
    let entry = decode_reply(&ok_bytes).unwrap();
    assert_eq!(entry.name, "report.txt");
    assert_eq!(entry.size, 16);
    assert_eq!(entry.sha256, Digest::hash(b"owner local file"));

    // Under a real non-root user on Unix, a chmod 000 file inside the workspace must be refused by DAC.
    #[cfg(unix)]
    // SAFETY: POSIX geteuid has no side effects.
    if unsafe { libc::geteuid() } != 0 {
        let secret = f.env.workspace.join("notes/unreadable.txt");
        fs::write(&secret, b"cannot read").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        req.target_path = secret.to_str().unwrap().into();
        let denied = execute_request(&req, [(501, 20), (501, 20)]);
        let _ = fs::set_permissions(&secret, fs::Permissions::from_mode(0o600));
        assert_eq!(
            decode_reply(&serde_json::to_vec(&denied).unwrap()),
            Err(ProofError::OutsideWorkspace)
        );
    }
}
