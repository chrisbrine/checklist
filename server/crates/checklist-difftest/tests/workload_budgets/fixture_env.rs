//! In-process S3 stub, local recovery root, and synthetic agent/browser enrollment.

use crate::backup_identity;
use crate::identity_fixture::{
    Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding,
};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use checklist_domain::identity::{BrokerBinding, Digest, Origin, Permission, encode_secret};
use checklist_object_operations::backups::ExactStorage;
use checklist_store_identity::{
    Credentials,
    browser::{BrowserPairFinish, BrowserPairStart},
};
use checklist_store_runtime::identity::{BrowserApproval, BrowserPeer};
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) struct S3Stub {
    origin: String,
    handle: JoinHandle<()>,
}

impl Drop for S3Stub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl S3Stub {
    pub(crate) async fn start() -> Self {
        let objects = Arc::new(Mutex::new(HashMap::new()));
        let app = axum::Router::new().fallback(s3_handler).with_state(objects);
        let (origin, handle) = crate::s3_loopback::serve(app).await;
        Self { origin, handle }
    }

    pub(crate) fn storage(&self, bucket: &str) -> ExactStorage {
        ExactStorage::connect(&self.origin, "us-east-1", "key", "secret", None, bucket).unwrap()
    }
}

type ObjectMap = Arc<Mutex<HashMap<String, Vec<u8>>>>;

async fn s3_handler(
    State(objects): State<ObjectMap>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let path = uri.path().trim_start_matches('/').to_owned();
    match method {
        Method::PUT => {
            objects.lock().unwrap().insert(path, body.to_vec());
            (StatusCode::OK, [("etag", "\"wl-v1\"")]).into_response()
        }
        Method::GET | Method::HEAD => {
            let found = objects.lock().unwrap().get(&path).cloned();
            let Some(bytes) = found else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let len = bytes.len().to_string();
            let resp_body = if method == Method::HEAD {
                axum::body::Body::empty()
            } else {
                axum::body::Body::from(bytes)
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("etag", "\"wl-v1\"")
                .header("content-length", len)
                .body(resp_body)
                .unwrap()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

pub(crate) async fn init_local_recovery() -> (PathBuf, ExactStorage) {
    let base = std::env::var_os("CHECKLIST_WORKLOAD_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("checklist-wl-{}", Uuid::new_v4().simple()));
    let root = base.join("backup-root");
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)
        .await
        .unwrap();
    let key = base.join("age.key");
    backup_identity::write(&key);
    tokio::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    let storage = ExactStorage::backup_root_with_identity(&root, &key).unwrap();
    (base, storage)
}

fn agent_caps() -> BTreeSet<String> {
    [
        "project_list",
        "project_resolve",
        "policy_get",
        "taxonomy_get",
        "task_get",
        "task_list",
        "task_context",
        "task_edit",
        "work_claim",
        "work_checkpoint",
        "changes_list",
        "history_list",
        "session_inbox",
        "diagnostics_summary",
        "events",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) async fn enroll_agents(f: &Fixture) -> (Credentials, Credentials) {
    let caps = agent_caps();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = caps.clone();
    let key = Key::new();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let bind_a = BrokerBinding {
        conversation: "wl-conv-a".into(),
        capabilities: caps.clone(),
        ..native_binding()
    };
    let bind_b = BrokerBinding {
        conversation: "wl-conv-b".into(),
        capabilities: caps,
        ..native_binding()
    };
    let a = f.agent(&key, &machine, &bind_a).await;
    let b = f.agent(&key, &machine, &bind_b).await;
    (a, b)
}

pub(crate) async fn enroll_browser(f: &Fixture) -> (Credentials, String) {
    let issuer = Uuid::new_v4().to_string();
    let key = Key::new();
    let session = encode_secret(&[19; 16]);
    let origin = "https://checklist-web.nalgrove.home.arpa:8444";
    let approval = build_browser_approval(&issuer, origin, key.public().fingerprint());
    let approved = f
        .service
        .approve_browser_reader(&f.operator, approval, &Origin::parse(origin).unwrap())
        .await
        .unwrap();
    let peer = BrowserPeer {
        login: "wl-reader",
        origin,
        session: &session,
    };
    let creds = complete_browser_pair(f, &issuer, &key, approved, peer).await;
    (creds, session)
}

fn build_browser_approval(issuer: &str, origin: &str, fp: Digest) -> BrowserApproval {
    serde_json::from_value(json!({
        "issuer_id": issuer,
        "login": "wl-reader",
        "web_origin": origin,
        "fingerprint": fp,
        "projects": [{
            "project_id": PROJECT,
            "capabilities": ["projects_read", "tickets_read", "epics_read", "events_read"]
        }],
        "reason": "cl-717 workload fixture"
    }))
    .unwrap()
}

async fn complete_browser_pair(
    f: &Fixture,
    issuer: &str,
    key: &Key,
    approved: checklist_store_identity::ApprovedEnrollment,
    peer: BrowserPeer<'_>,
) -> Credentials {
    let start = f
        .service
        .credentials()
        .browser_pair_challenge(
            BrowserPairStart {
                issuer_id: issuer.to_owned(),
                approval_id: approved.approval_id,
                code: approved.code.clone(),
                public_key: key.public(),
            },
            peer.clone(),
        )
        .await
        .unwrap();
    let mut env = start.envelope;
    env.command_id = Uuid::new_v4();
    let finish = BrowserPairFinish {
        issuer_id: issuer.to_owned(),
        approval_id: approved.approval_id,
        code: approved.code,
        challenge_id: env.challenge_id,
        command_id: env.command_id,
        public_key: key.public(),
        signature: key.sign(&env),
    };
    f.service
        .credentials()
        .browser_pair_finish(finish, peer)
        .await
        .unwrap()
}
