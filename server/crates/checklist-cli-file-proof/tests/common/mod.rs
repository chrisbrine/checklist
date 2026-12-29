use checklist_cli_file_proof::{
    DEFAULT_PROOF_TTL_SECS, EntryKind, HashLimits, HostIdentity, ProofAdmission, ProofError,
    ProofRequest, RequestBinding, SignedReferenceSave, WorkspaceTarget, hash_workspace_entry,
    sign_hashed_reference_save, workspace_fingerprint,
};
use checklist_domain::identity::{Attestor, Digest, encode_secret};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn dir_identity(path: &Path) -> (u64, u64) {
    #[cfg(unix)]
    {
        let meta = fs::metadata(path).unwrap();
        (meta.dev(), meta.ino())
    }
    #[cfg(windows)]
    {
        let dir = checklist_cli_host::win32::fs::open_nofollow(path, false).unwrap();
        let info = checklist_cli_host::win32::fs::file_info(&dir).unwrap();
        (info.volume_serial, info.file_index)
    }
}

pub(crate) fn sign_entry(
    workspace_root: &Path,
    target: &Path,
    req: &ProofRequest,
    attestor: &Attestor,
    now_secs: i64,
    limits: HashLimits,
) -> Result<SignedReferenceSave, ProofError> {
    let hashed = hash_workspace_entry(
        workspace_root,
        target,
        req.workspace.root_ref,
        req.workspace.root_fingerprint,
        req.kind,
        limits,
    )?;
    sign_hashed_reference_save(hashed, req, attestor, now_secs)
}

pub(crate) struct WorkspaceEnv {
    pub(crate) base: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) outside: PathBuf,
    pub(crate) root_ref: Uuid,
    pub(crate) fingerprint: Digest,
    pub(crate) attestor: Attestor,
}

impl WorkspaceEnv {
    pub(crate) fn new(tag: &str, canary: &str) -> Self {
        let base = std::env::temp_dir().join(format!("cl926-{tag}-{}", Uuid::new_v4().simple()));
        let workspace_raw = base.join(canary);
        let outside_raw = base.join("outside-foreign-926");
        fs::create_dir_all(&workspace_raw).unwrap();
        fs::create_dir_all(&outside_raw).unwrap();
        let workspace = fs::canonicalize(&workspace_raw).unwrap();
        let outside = fs::canonicalize(&outside_raw).unwrap();
        #[cfg(windows)]
        let (workspace, outside) = (
            checklist_cli_host::win32::fs::strip_verbatim(&workspace),
            checklist_cli_host::win32::fs::strip_verbatim(&outside),
        );
        let (dev, ino) = dir_identity(&workspace);
        let root_ref = Uuid::new_v4();
        let fingerprint = workspace_fingerprint(root_ref, dev, ino).unwrap();
        let attestor = Attestor::from_pkcs8(&Attestor::generate_key().unwrap()).unwrap();
        Self {
            base,
            workspace,
            outside,
            root_ref,
            fingerprint,
            attestor,
        }
    }

    pub(crate) fn request(&self, kind: EntryKind) -> ProofRequest {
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
                token: format!("v1.{}", encode_secret(&[7_u8; 32])),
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

impl Drop for WorkspaceEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}
