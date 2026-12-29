use super::{FILE, Issuers, MachineStore};
use serde_json::{Value, json};
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) mod signing;
const WORKSPACE: &str = "/workspaces/project";
const SCOPE: &str = "codex_container";

fn template(subagent: Option<&str>, parent: Option<&str>) -> Value {
    json!({"provider":"codex","native_installation":"nalgrove-agent-codex-1","conversation":"template",
           "subagent":subagent,"parent_session":parent,"workspace_id":"workspace-1","root_ref":"root-1",
           "root_fingerprint":"ab".repeat(32),"binding_scope":SCOPE,"roles":["worker"],"capabilities":["full"]})
}
fn record(workspaces: Value) -> Value {
    json!({"origin":"https://checklist.example.test",
           "installation":{"server_id":Uuid::new_v4(),"incarnation":Uuid::new_v4()},
           "ca_pem":null,"attestor_pkcs8":[1,2,3],"machine_credentials":{"generation":1},"workspaces":workspaces})
}
fn one_workspace() -> Value {
    record(json!([{"path": WORKSPACE, "binding": template(None, None)}]))
}
pub(crate) struct State(PathBuf);
impl State {
    fn new(rec: &Value) -> Self {
        let dir = std::env::temp_dir().join(format!("cl-machine-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(FILE), serde_json::to_vec(rec).unwrap()).unwrap();
        let state = Self(dir);
        state.modes(0o700, 0o600);
        state
    }
    fn modes(&self, dir: u32, file: u32) {
        fs::set_permissions(self.0.join(FILE), Permissions::from_mode(file)).unwrap();
        fs::set_permissions(&self.0, Permissions::from_mode(dir)).unwrap();
    }
    fn raw(&self) -> Value {
        serde_json::from_slice(&fs::read(self.0.join(FILE)).unwrap()).unwrap()
    }
    pub(crate) fn open(&self) -> MachineStore {
        MachineStore::open(&self.0).unwrap()
    }
}
impl Drop for State {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[test]
fn state_that_is_not_private_or_not_exact_refuses() {
    let state = State::new(&one_workspace());
    assert!(MachineStore::open(&state.0).is_ok());
    for (d, f) in [
        (0o750, 0o600),
        (0o701, 0o600),
        (0o700, 0o640),
        (0o700, 0o604),
    ] {
        state.modes(d, f);
        assert!(MachineStore::open(&state.0).is_err(), "{d:o} {f:o}");
    }
    let linked = State::new(&one_workspace());
    let target = linked.0.join("target.json");
    fs::rename(linked.0.join(FILE), &target).unwrap();
    symlink(&target, linked.0.join(FILE)).unwrap();
    assert!(MachineStore::open(&linked.0).is_err());
    let mut extra = one_workspace();
    extra["unknown"] = json!(true);
    assert!(MachineStore::open(&State::new(&extra).0).is_err());
    assert!(MachineStore::open(&State::new(&record(json!([]))).0).is_err());
}
#[test]
fn binding_comes_only_from_a_matching_root_conversation_template() {
    let state = State::new(&record(json!([
        {"path": WORKSPACE, "binding": template(None, None)},
        {"path": "/workspaces/subagent", "binding": template(Some("child"), Some("parent"))},
        {"path": "/workspaces/parent", "binding": template(None, Some("parent"))},
    ])));
    let (store, conv) = (state.open(), Uuid::new_v4());
    let b = store.binding(WORKSPACE, SCOPE, conv, None, None).unwrap();
    assert_eq!(
        (b.conversation, b.binding_scope),
        (conv.hyphenated().to_string(), SCOPE.into())
    );
    assert!(b.subagent.is_none() && b.parent_session.is_none());
    for (ws, scope) in [
        (WORKSPACE, "claude_container"),
        ("/workspaces/other", SCOPE),
        ("/workspaces/subagent", SCOPE),
        ("/workspaces/parent", SCOPE),
    ] {
        assert!(store.binding(ws, scope, conv, None, None).is_none());
    }
}
#[test]
fn rotated_credential_replaces_only_that_field_atomically() {
    let state = State::new(&one_workspace());
    let (before, next) = (state.raw(), state.0.join(format!("{FILE}.next")));
    fs::write(&next, b"stale").unwrap();
    fs::set_permissions(&next, Permissions::from_mode(0o644)).unwrap();
    state.open().save(&json!({"generation": 2})).unwrap();
    let mut after = state.raw();
    assert_eq!(after["machine_credentials"], json!({"generation": 2}));
    after["machine_credentials"] = before["machine_credentials"].clone();
    assert_eq!(
        (after, fs::read(&next).unwrap()),
        (before, b"stale".to_vec())
    );
    let prefix = format!(".{FILE}.");
    let leftovers = fs::read_dir(&state.0)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .count();
    assert_eq!(
        (
            leftovers,
            fs::metadata(state.0.join(FILE)).unwrap().mode() & 0o7777
        ),
        (0, 0o600)
    );
    assert!(MachineStore::open(&state.0).is_ok());
}
#[test]
fn a_credential_write_over_a_new_pairing_refuses() {
    let state = State::new(&one_workspace());
    let store = state.open();
    store.save(&json!({"generation": 2})).unwrap();
    let mut paired = one_workspace();
    paired["machine_credentials"] = json!({"generation": 7});
    fs::write(state.0.join(FILE), serde_json::to_vec(&paired).unwrap()).unwrap();
    assert!(store.save(&json!({"generation": 3})).is_err());
    assert_eq!(state.raw(), paired);
}
#[test]
fn issuer_state_opens_at_first_use_after_pairing() {
    let root = std::env::temp_dir().join(format!("cl-issuers-{}", Uuid::new_v4()));
    let dir = root.join("agent-codex-1-codex");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    let issuers = Issuers::new(&root);
    let absent = issuers.get("agent-claude-1-claude").unwrap().is_none();
    let unpaired = issuers.get("agent-codex-1-codex").unwrap().is_none();
    let path = dir.join(FILE);
    fs::write(&path, serde_json::to_vec(&one_workspace()).unwrap()).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    let paired = issuers.get("agent-codex-1-codex").unwrap().unwrap();
    let again = issuers.get("agent-codex-1-codex").unwrap().unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let cached = issuers.get("agent-codex-1-codex").is_ok();
    fs::remove_dir_all(&root).unwrap();
    assert!(absent && unpaired && cached && std::sync::Arc::ptr_eq(&paired, &again));
    assert_eq!(paired.origin(), "https://checklist.example.test");
}
#[test]
fn child_binding_copies_full_root_authority_and_requires_parent_identity() {
    let state = State::new(&one_workspace());
    let (store, conv, parent) = (state.open(), Uuid::new_v4(), Uuid::new_v4().to_string());
    let root = store.binding(WORKSPACE, SCOPE, conv, None, None).unwrap();
    let child = store
        .binding(WORKSPACE, SCOPE, conv, Some("agent-one"), Some(&parent))
        .unwrap();
    assert_eq!(
        (child.conversation, child.roles, child.capabilities),
        (root.conversation, root.roles, root.capabilities)
    );
    assert_eq!(
        (child.subagent.as_deref(), child.parent_session.as_deref()),
        (Some("agent-one"), Some(parent.as_str()))
    );
    assert!(
        store
            .binding(WORKSPACE, SCOPE, conv, Some("agent-one"), None)
            .is_none()
    );
    assert!(
        store
            .binding(WORKSPACE, SCOPE, conv, None, Some(&parent))
            .is_none()
    );
}
#[test]
fn machine_store_reuses_cached_server_and_parsed_attestor() {
    let mut rec = one_workspace();
    rec["attestor_pkcs8"] = json!(checklist_client::commands::Attestor::generate_key().unwrap());
    let state = State::new(&rec);
    let store = state.open();
    assert!(store.server.lock().unwrap().is_none() && store.attestor.lock().unwrap().is_none());
    let (s1, s2) = (
        store.shared_server().unwrap(),
        store.shared_server().unwrap(),
    );
    let (a1, a2) = (
        store.shared_attestor().unwrap(),
        store.shared_attestor().unwrap(),
    );
    assert_eq!(
        (s1.origin(), a1.fingerprint()),
        (s2.origin(), a2.fingerprint())
    );
    assert!(store.server.lock().unwrap().is_some() && store.attestor.lock().unwrap().is_some());
}
