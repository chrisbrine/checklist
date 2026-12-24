//! Native Linux container regression tests for canonical host path round-tripping
//! in `file_scopes` (`work_claim` -> `work_scope_adjust` and other non-frozen callers).
#![cfg(target_os = "linux")]

use checklist_cli_capture::{
    MachineProof, SourceSigner,
    file_scopes::{self, Roots},
};
use checklist_cli_container_host::contained;
use checklist_client::commands::{
    Installation,
    mcp::channel::{FileScopeCommand, FileScopeReport, RequestedFile, SignedFileScopes},
};
use checklist_domain::{
    authority::{Access, FILE_SCOPE_PURPOSE, FileScopeBinding, VerifiedFiles, VerifiedHostFiles},
    identity::{Attestor, Digest, Envelope, PublicKey, encode_secret},
};
use serde_json::{Map, Value, json};
use std::{
    fs::{self, File},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::{MetadataExt, symlink},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

const CONTAINER_WS: &str = "/workspaces/darklord";
const ORIGIN: &str = "https://checklist.example";
const MACHINE_ID: &str = "fixture-container-issuer";
const MACHINE_GEN: &str = "2";
const PROJECT: &str = "fixture-project";

struct ContainerScopeFixture {
    root: PathBuf,
    host_path: String,
    host: File,
    provider: OwnedFd,
    physical_root: String,
    mount_id: u64,
    mountinfo: PathBuf,
}

impl ContainerScopeFixture {
    fn new() -> Self {
        let root = supported_base().join(format!("cl805-container-{}", Uuid::new_v4()));
        let ws = root.join("srv/ai/workspaces/darklord");
        fs::create_dir_all(ws.join("src/vendor")).unwrap();
        for (rel, body) in [
            ("src/lib.rs", "pub fn ok() {}\n"),
            ("src/added.rs", "pub fn add() {}\n"),
            ("src/container.rs", "pub fn ctr() {}\n"),
            ("src/vendor/inner.rs", "pub fn v() {}\n"),
        ] {
            fs::write(ws.join(rel), body).unwrap();
        }
        let host_path = ws.to_str().unwrap().to_owned();
        let provider = contained::open_dir(Path::new("/"), &host_path).unwrap();
        let host = File::open(&ws).unwrap();
        let h_meta = host.metadata().unwrap();
        let p_meta = File::from(provider.try_clone().unwrap())
            .metadata()
            .unwrap();
        assert_eq!((h_meta.dev(), h_meta.ino()), (p_meta.dev(), p_meta.ino()));
        let probe = file_scopes::resolve(
            Roots {
                host: &host,
                provider: &provider,
                host_path: &host_path,
                provider_path: &host_path,
                provider_mountinfo: Path::new("/proc/self/mountinfo"),
            },
            &[],
            false,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let fixture = Self {
            mount_id: statx_mount_id(&host),
            mountinfo: root.join("provider.mountinfo"),
            root,
            host_path,
            host,
            provider,
            physical_root: probe.root,
        };
        fixture.write_mountinfo(None);
        fixture
    }

    fn write_mountinfo(&self, shadow: Option<&str>) {
        let escaped = self.physical_root.replace(' ', "\\040");
        let mut content = format!(
            "{} 1 0:1 {escaped} {CONTAINER_WS} rw - xfs /dev/test rw\n",
            self.mount_id
        );
        if let Some(sub) = shadow {
            content.push_str(&format!(
                "{} {} 0:2 /foreign {CONTAINER_WS}/{sub} rw - ext4 /dev/shadow rw\n",
                self.mount_id + 1,
                self.mount_id
            ));
        }
        fs::write(&self.mountinfo, content).unwrap();
    }

    fn resolve(
        &self,
        files: &[RequestedFile],
        frozen: bool,
    ) -> io::Result<file_scopes::ResolvedScopes> {
        file_scopes::resolve(
            Roots {
                host: &self.host,
                provider: &self.provider,
                host_path: &self.host_path,
                provider_path: CONTAINER_WS,
                provider_mountinfo: &self.mountinfo,
            },
            files,
            frozen,
            std::time::Instant::now() + Duration::from_secs(5),
        )
    }

    fn resolve_err(&self, files: &[RequestedFile], frozen: bool) -> String {
        self.resolve(files, frozen)
            .err()
            .expect("expected refusal")
            .to_string()
    }
}

impl Drop for ContainerScopeFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn supported_base() -> PathBuf {
    let candidates = [
        fs::canonicalize(std::env::temp_dir()).unwrap(),
        PathBuf::from("/dev/shm"),
    ];
    candidates
        .into_iter()
        .find(|dir| dir.is_dir() && probe_supported(dir))
        .expect("no supported filesystem found for container file scope test")
}

fn probe_supported(dir: &Path) -> bool {
    let (Ok(file), Some(path)) = (File::open(dir), dir.to_str()) else {
        return false;
    };
    let Ok(provider) = file.try_clone() else {
        return false;
    };
    let provider = provider.into();
    let files = single_req(&format!("probe-{}", Uuid::new_v4()), "read");
    file_scopes::resolve(
        Roots {
            host: &file,
            provider: &provider,
            host_path: path,
            provider_path: path,
            provider_mountinfo: Path::new("/proc/self/mountinfo"),
        },
        &files,
        false,
        std::time::Instant::now() + Duration::from_secs(5),
    )
    .is_ok()
}

fn single_req(path: &str, access: &str) -> Vec<RequestedFile> {
    RequestedFile::parse_list(&json!([{"path": path, "access": access}])).unwrap()
}

fn statx_mount_id(file: &File) -> u64 {
    let mut data = MaybeUninit::<libc::statx>::uninit();
    // SAFETY: AT_EMPTY_PATH inspects the open descriptor and writes statx on success.
    let rc = unsafe {
        libc::statx(
            file.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_MNT_ID,
            data.as_mut_ptr(),
        )
    };
    assert_eq!(rc, 0, "statx mount id failed");
    // SAFETY: statx returned 0 so `data` is initialized.
    unsafe { data.assume_init() }.stx_mnt_id
}

fn sign_and_verify(
    fixture: &ContainerScopeFixture,
    method: &str,
    files: &[RequestedFile],
) -> SignedFileScopes {
    let pkcs8 = Attestor::generate_key().unwrap();
    let key = Attestor::from_pkcs8(&pkcs8).unwrap().public_key();
    let installation = Installation {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let signer = SourceSigner::new(
        MachineProof {
            origin: ORIGIN,
            installation,
            machine_id: MACHINE_ID,
            machine_generation: MACHINE_GEN,
        },
        &pkcs8,
    )
    .unwrap();
    let command_id = Uuid::new_v4();
    let proof = format!("v1.{}", encode_secret(&[7; 32]));
    let args = json!({"file_scopes": files}).as_object().unwrap().clone();
    let binding = FileScopeBinding {
        session_id: "session-1".into(),
        session_generation: 1,
        workspace_id: "ws-darklord".into(),
        workspace_revision: 1,
        root_fingerprint: Digest::hash(b"darklord-root"),
    };
    let cmd = FileScopeCommand {
        method,
        project: PROJECT,
        command: command_id,
        admission: &proof,
        arguments: &args,
        binding: &binding,
        deadline: Instant::now() + Duration::from_secs(10),
    };
    let coords = fixture.resolve(files, cmd.uses_frozen_scopes()).unwrap();
    let report = FileScopeReport {
        binding: binding.clone(),
        root: coords.root,
        storage: coords.storage,
        files: coords.files,
    };
    let signed = signer.file_scopes(cmd, report).unwrap();
    verify_signed(
        (&key, installation),
        method,
        (command_id, &proof),
        &args,
        &signed,
    );
    signed
}

fn verify_signed(
    (key, installation): (&PublicKey, Installation),
    method: &str,
    (command_id, proof): (Uuid, &str),
    args: &Map<String, Value>,
    signed: &SignedFileScopes,
) {
    let env: Envelope = serde_json::from_value(json!({
        "v": 1, "purpose": FILE_SCOPE_PURPOSE,
        "server_id": installation.server_id, "incarnation": installation.incarnation,
        "origin": ORIGIN, "issuer_id": MACHINE_ID, "issuer_generation": MACHINE_GEN,
        "challenge_id": command_id, "challenge_nonce": proof.strip_prefix("v1.").unwrap(),
        "expires_at": signed.expires_at, "method": method, "project_id": PROJECT,
        "command_id": command_id, "payload_sha256": signed.report.payload(args).unwrap(),
    }))
    .unwrap();
    key.verify(&env, &signed.signature).unwrap();
    let b = &signed.report.binding;
    let verified = VerifiedFiles::from_verified_host(VerifiedHostFiles {
        workspace: b.workspace_id.clone(),
        workspace_revision: b.workspace_revision,
        root_fingerprint: b.root_fingerprint.as_bytes().try_into().unwrap(),
        session: b.session_id.clone(),
        generation: b.session_generation,
        storage: &signed.report.storage,
        root: &signed.report.root,
        files: signed.report.files.clone(),
    })
    .unwrap();
    assert_eq!(verified.files(), signed.report.files.as_slice());
}

#[test]
fn container_work_scope_adjust_round_trips_canonical_paths_and_signs_proof() {
    let fixture = ContainerScopeFixture::new();
    let claimed = sign_and_verify(&fixture, "work_claim", &single_req("src/lib.rs", "write"));
    let returned = &claimed.report.files[0].canonical_path;
    assert_eq!(*returned, format!("{}/src/lib.rs", fixture.physical_root));

    let adjust_req = RequestedFile::parse_list(&json!([
        {"path": returned, "access": "write"},
        {"path": "src/added.rs", "access": "write"},
        {"path": format!("{CONTAINER_WS}/src/container.rs"), "access": "read"}
    ]))
    .unwrap();
    for method in [
        "work_scope_adjust",
        "work_checkpoint",
        "work_delegate",
        "work_takeover",
        "batch_prepare",
    ] {
        let signed = sign_and_verify(&fixture, method, &adjust_req);
        assert_eq!(signed.report.files[0], claimed.report.files[0]);
        assert_eq!(
            signed.report.files[1].canonical_path,
            format!("{}/src/added.rs", fixture.physical_root)
        );
        assert_eq!(
            signed.report.files[2].canonical_path,
            format!("{}/src/container.rs", fixture.physical_root)
        );
        assert_eq!(signed.report.files[2].access, Access::Read);
    }

    let root_signed = sign_and_verify(
        &fixture,
        "work_scope_adjust",
        &single_req(&claimed.report.root, "read"),
    );
    assert_eq!(
        root_signed.report.files[0].canonical_path,
        fixture.physical_root
    );
    let frozen_ok = sign_and_verify(&fixture, "batch_claim", &single_req(returned, "write"));
    assert_eq!(frozen_ok.report.files[0], claimed.report.files[0]);
    let frozen_container = single_req(&format!("{CONTAINER_WS}/src/lib.rs"), "write");
    assert_eq!(
        fixture.resolve_err(&frozen_container, true),
        "FILE_SCOPE_OUTSIDE_WORKSPACE"
    );
}

#[test]
fn container_file_scopes_refuse_siblings_traversals_and_escapes() {
    let fixture = ContainerScopeFixture::new();
    let ws = PathBuf::from(&fixture.host_path);
    symlink("/etc/passwd", ws.join("escape_abs")).unwrap();
    symlink("../../outside", ws.join("escape_rel")).unwrap();
    symlink(
        format!("{}/src/lib.rs", fixture.physical_root),
        ws.join("escape_host"),
    )
    .unwrap();
    symlink(format!("{CONTAINER_WS}/missing"), ws.join("dangling")).unwrap();

    let p = &fixture.physical_root;
    let cases = [
        (
            format!("{p}-other/src/lib.rs"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            format!("{CONTAINER_WS}-other/src/lib.rs"),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        ("/etc/passwd".into(), "FILE_SCOPE_OUTSIDE_WORKSPACE"),
        (
            "/workspaces/other/src/lib.rs".into(),
            "FILE_SCOPE_OUTSIDE_WORKSPACE",
        ),
        (
            format!("{p}/../other/src/lib.rs"),
            "FILE_SCOPE_INVALID_PATH",
        ),
        (format!("{p}/src/../secret.rs"), "FILE_SCOPE_INVALID_PATH"),
        (format!("{p}/escape_abs"), "FILE_SCOPE_OUTSIDE_WORKSPACE"),
        (format!("{p}/escape_host"), "FILE_SCOPE_OUTSIDE_WORKSPACE"),
        (format!("{p}/escape_rel"), "FILE_ACCESS_REQUIRED"),
        (format!("{p}/dangling"), "FILE_ACCESS_REQUIRED"),
    ];
    for (path, expected) in cases {
        let err = fixture.resolve_err(&single_req(&path, "write"), false);
        assert_eq!(err, expected, "{path}");
        assert!(!err.contains(&fixture.physical_root), "{err}");
        assert!(!err.contains(&fixture.host_path), "{err}");
    }
}

#[test]
fn container_file_scopes_refuse_mount_shadows_via_canonical_paths() {
    let fixture = ContainerScopeFixture::new();
    fixture.write_mountinfo(Some("src/vendor"));
    let p = &fixture.physical_root;
    for blocked in [
        format!("{p}/src/vendor/inner.rs"),
        format!("{p}/src"),
        p.clone(),
    ] {
        let err = fixture.resolve_err(&single_req(&blocked, "write"), false);
        assert_eq!(err, "FILE_ACCESS_REQUIRED", "{blocked}");
        assert!(!err.contains(p), "{err}");
    }
    let ok = fixture
        .resolve(&single_req(&format!("{p}/src/lib.rs"), "write"), false)
        .unwrap();
    assert_eq!(ok.files[0].canonical_path, format!("{p}/src/lib.rs"));
}
