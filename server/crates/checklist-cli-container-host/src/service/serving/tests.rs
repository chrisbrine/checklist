use super::*;
use crate::config::Issuer;
use crate::container::LiveContainer;
use crate::procfs::Stat;
use crate::service::{peer, workspace};
use crate::stdio::{Kind, Stdio};
use serde_json::json;
use std::fs::{self, File, Permissions};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, duplex};

mod notice;

const ORIGIN: &str = "https://checklist.example.test";

#[test]
fn shared_selector_ignores_session_turn_and_argument_ids() {
    let id = Uuid::new_v4().to_string();
    let mut req =
        json!({"params":{"arguments":{"threadId":id},"_meta":{"sessionId":id,"turnId":id}}});
    assert_eq!(required_thread(&req), Err(Refusal::CodexThreadRequired));
    req["params"]["_meta"]["threadId"] = json!(id);
    assert_eq!(required_thread(&req).unwrap().to_string(), id);
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn find_dir(root: &Path, pred: impl Fn(&Path) -> bool) -> PathBuf {
    let entries = fs::read_dir(root).unwrap().filter_map(Result::ok);
    entries.map(|e| e.path()).find(|p| pred(p)).unwrap()
}

fn dynamic_workspace_dir() -> (String, String) {
    let plain =
        |p: &Path| is_dir(p) && !fs::symlink_metadata(p.join(".git")).is_ok_and(|m| m.is_file());
    let dir = if plain(Path::new("/workspaces/checklist")) {
        PathBuf::from("/workspaces/checklist")
    } else {
        find_dir(Path::new("/workspaces"), plain)
    };
    let nested = find_dir(&dir, is_dir);
    (
        dir.to_str().unwrap().into(),
        nested.to_str().unwrap().into(),
    )
}

fn sample_catalog() -> Vec<Value> {
    vec![
        json!({"name":"task_get","annotations":{"readOnlyHint":true}}),
        json!({"name":"work_source_capture","annotations":{"readOnlyHint":false}}),
    ]
}

fn sock_stdio() -> Stdio {
    let (sock, _) = std::os::unix::net::UnixStream::pair().unwrap();
    Stdio {
        fd: OwnedFd::from(sock),
        kind: Kind::Socket,
    }
}

fn fake_channel(
    proc: PathBuf,
    entry: Issuer,
    read_only: bool,
    configured: Vec<(String, String)>,
) -> Arc<Channel> {
    let container = LiveContainer {
        name: "synthetic".into(),
        id: "a".repeat(64),
        pid_namespace: "pid:[1]".into(),
        mount_namespace: "mnt:[2]".into(),
        net_namespace: "net:[3]".into(),
    };
    let ends = [
        peer::End::Pipe("pipe:[1]".into()),
        peer::End::Pipe("pipe:[2]".into()),
    ];
    Arc::new(Channel {
        container,
        provider: ProviderKind::Claude,
        issuer: entry.name.clone(),
        read_only,
        workspace: None,
        configured,
        requests: sock_stdio(),
        replies: sock_stdio(),
        shim: (
            41,
            Stat {
                ppid: 40,
                start: 41,
            },
        ),
        parent: (40, Stat { ppid: 1, start: 40 }),
        user: (1000, 1000),
        ends,
        net: OwnedFd::from(File::open("/dev/null").unwrap()),
        proc,
        entry,
        dynamic: Default::default(),
        conflict: None,
    })
}

struct ServingFixture {
    dir: PathBuf,
    approved: String,
    scratch: String,
    worktree: String,
    proc: PathBuf,
    state_dir: PathBuf,
}

impl ServingFixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-serving-{}", Uuid::new_v4()));
        let approved = dir.join("approved");
        let scratch = dir.join("home/agent/.t3/scratch/session");
        let worktree = dir.join("home/agent/.t3/worktrees/linked");
        let (proc, state_dir) = (dir.join("proc"), dir.join("state"));
        for p in [&approved, &scratch, &worktree, &proc.join("40"), &state_dir] {
            fs::create_dir_all(p).unwrap();
        }
        let target = approved.join(".git/worktrees/linked");
        fs::create_dir_all(&target).unwrap();
        let dotgit = worktree.join(".git");
        fs::write(&dotgit, format!("gitdir: {}\n", target.display())).unwrap();
        fs::write(target.join("gitdir"), format!("{}\n", dotgit.display())).unwrap();
        symlink("/", proc.join("40/root")).unwrap();
        symlink(&approved, proc.join("40/cwd")).unwrap();
        let approved = approved.to_str().unwrap().to_owned();
        let binding = json!({"provider":"claude","native_installation":"nalgrove-claude-1","conversation":"template","workspace_id":"ws-1","root_ref":"r-1","root_fingerprint":"ab".repeat(32),"binding_scope":"claude_container","roles":["worker"],"capabilities":["full"]});
        let record = json!({"origin":ORIGIN,"installation":{"server_id":Uuid::new_v4(),"incarnation":Uuid::new_v4()},"ca_pem":null,"attestor_pkcs8":[1,2,3],"machine_credentials":{"generation":1},"workspaces":[{"path":approved,"binding":binding}]});
        let file = state_dir.join("machine.json");
        fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&state_dir, Permissions::from_mode(0o700)).unwrap();
        let scratch = scratch.to_str().unwrap().into();
        let worktree = worktree.to_str().unwrap().into();
        Self {
            dir,
            approved,
            scratch,
            worktree,
            proc,
            state_dir,
        }
    }

    fn set_cwd(&self, target: &str) {
        let link = self.proc.join("40/cwd");
        let _ = fs::remove_file(&link);
        symlink(target, link).unwrap();
    }

    fn channel(
        &self,
        cwd: &str,
        read_only: bool,
        sibling: Option<&str>,
    ) -> (Arc<Channel>, Workspace, Arc<MachineStore>) {
        self.set_cwd(cwd);
        let entry = Issuer {
            name: "synthetic".into(),
            container: "synthetic".into(),
            provider: ProviderKind::Claude,
            workspaces: vec![self.approved.clone()],
            codex_shared_app_server: false,
        };
        let ws = workspace::matching(&Process::new(&self.proc, 40), &entry)
            .unwrap()
            .unwrap();
        let mut configured = vec![("synthetic".into(), self.approved.clone())];
        if let Some(other) = sibling {
            configured.push(("other".into(), other.into()));
        }
        let ch = fake_channel(self.proc.clone(), entry, read_only, configured);
        (
            ch,
            ws,
            Arc::new(MachineStore::open(&self.state_dir).unwrap()),
        )
    }

    async fn initial_tools(
        &self,
        ch: &Arc<Channel>,
        ws: &Workspace,
        store: &Arc<MachineStore>,
        can_git: fn() -> bool,
    ) -> Vec<String> {
        let (issuers, registry) = (Issuers::new(&self.dir), Registry::default());
        let notice = Arc::new(Mutex::new(CatalogNotice::default()));
        let mut host = Sessions {
            channel: ch,
            workspace: ws,
            store,
            issuers: &issuers,
            registry: &registry,
            pinned_claude: Cell::new(None),
            host_can_capture: can_git,
            notice: Arc::clone(&notice),
        };
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}});
        tool_names(&drive(&mut host, notice, &[init, list_req(2)], 2).await[1])
    }
}

impl Drop for ServingFixture {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.state_dir, Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn drive<H: Host>(
    host: &mut H,
    notice: Arc<Mutex<CatalogNotice>>,
    reqs: &[Value],
    expected: usize,
) -> Vec<Value> {
    let ((mut client_in, shim_in), (shim_out, client_out)) = (duplex(64 * 1024), duplex(64 * 1024));
    let client = async move {
        for req in reqs {
            client_in
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
        }
        let mut lines = BufReader::new(client_out).lines();
        let mut seen = Vec::with_capacity(expected);
        while seen.len() < expected {
            let text = lines.next_line().await.unwrap().expect("JSON line");
            seen.push(serde_json::from_str(&text).unwrap());
        }
        drop(client_in);
        assert_eq!(
            lines.next_line().await.unwrap(),
            None,
            "unexpected extra line"
        );
        seen
    };
    let writer = NoticeWriter::new(shim_out, notice);
    let (seen, served) = tokio::join!(client, serve_io(host, (ORIGIN, false), shim_in, writer));
    served.unwrap();
    seen
}

fn list_req(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{}})
}

fn tool_names(reply: &Value) -> Vec<String> {
    let tools = reply["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

fn has_capture(tools: &[String]) -> bool {
    tools.iter().any(|t| t == "work_source_capture")
}

#[tokio::test]
async fn dynamically_bindable_workspaces_publish_work_source_capture_on_initial_tools_list() {
    let (dynamic_dir, _) = dynamic_workspace_dir();
    let fixture = ServingFixture::new();

    // Dynamic folder has its own stored catalog; fallback catalog is empty.
    let (ch, ws, store) = fixture.channel(&dynamic_dir, false, None);
    assert!(!ws.repo_bound && !ch.is_dynamic());
    store.catalogs.remember(&dynamic_dir, &sample_catalog());
    let tools = fixture.initial_tools(&ch, &ws, &store, || true).await;
    assert!(has_capture(&tools) && tools.iter().any(|t| t == "project_workspace_bind"));
    assert!(!has_capture(
        &fixture.initial_tools(&ch, &ws, &store, || false).await
    ));

    // Dynamic folder has no catalog yet; fallback workspace catalog has work_source_capture.
    let fb = ServingFixture::new();
    let (ch, ws, store) = fb.channel(&dynamic_dir, false, None);
    store.catalogs.remember(&fb.approved, &sample_catalog());
    assert!(has_capture(
        &fb.initial_tools(&ch, &ws, &store, || true).await
    ));
}

#[tokio::test]
async fn read_only_non_workspaces_and_disallowed_paths_omit_work_source_capture() {
    let (dyn_dir, nested) = dynamic_workspace_dir();
    let f = ServingFixture::new();
    let cases = [
        ("ro dynamic", dyn_dir.as_str(), true, None),
        ("ro static", f.approved.as_str(), true, None),
        ("non-workspaces worktree", f.worktree.as_str(), false, None),
        ("non-workspaces scratch", f.scratch.as_str(), false, None),
        ("nested under dynamic", nested.as_str(), false, None),
        ("workspaces root", "/workspaces", false, None),
        (
            "approved by sibling",
            dyn_dir.as_str(),
            false,
            Some(dyn_dir.as_str()),
        ),
    ];
    for (label, cwd, ro, sibling) in cases {
        let (ch, ws, store) = f.channel(cwd, ro, sibling);
        store.catalogs.remember(&f.approved, &sample_catalog());
        store.catalogs.remember(&dyn_dir, &sample_catalog());
        let tools = f.initial_tools(&ch, &ws, &store, || true).await;
        assert!(!has_capture(&tools), "{label}");
    }
    let (ch, ws, store) = f.channel(&dyn_dir, false, None);
    store.catalogs.remember(&dyn_dir, &sample_catalog());
    f.set_cwd(&f.scratch);
    assert!(!has_capture(
        &f.initial_tools(&ch, &ws, &store, || true).await
    ));
    let (ch, ws, store) = f.channel(&f.approved, false, None);
    store.catalogs.remember(&f.approved, &sample_catalog());
    assert!(has_capture(
        &f.initial_tools(&ch, &ws, &store, || true).await
    ));
}
