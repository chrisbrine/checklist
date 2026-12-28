use super::*;
use crate::{
    admission::ProviderKind,
    config::Issuer,
    container::LiveContainer,
    conversation::codex_workspace::Directory,
    procfs::Stat,
    service::{peer, workspace::dir_identity},
    stdio::{Kind, Stdio},
};
use serde_json::json;
use std::{
    fs::{self, File, Permissions},
    os::{
        fd::OwnedFd,
        unix::fs::{PermissionsExt, symlink},
    },
    path::PathBuf,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

const ORIGIN: &str = "https://checklist.example.test";
const APPROVED: &str = "/approved";
const FOLDER: &str = "/workspaces/project";
const SIBLING: &str = "/workspaces/sibling";
const LINKED: &str = "/home/agent/.t3/worktrees/linked";
const SCRATCH: &str = "/home/agent/.t3/scratch/session";

#[test]
fn shared_selector_ignores_session_turn_and_argument_ids() {
    let id = Uuid::new_v4().to_string();
    let mut request = json!({"params":{
        "arguments":{"threadId":id},
        "_meta":{"sessionId":id,"turnId":id}
    }});
    assert_eq!(
        proof::required_thread(&request),
        Err(Refusal::CodexThreadRequired)
    );
    request["params"]["_meta"]["threadId"] = json!(id);
    assert_eq!(proof::required_thread(&request).unwrap().to_string(), id);
}

type Serving = (Arc<Channel>, Workspace, Arc<MachineStore>);

/// A container root in a temporary directory, the provider's `/proc/40` entry that
/// points into it and the issuer's machine state. The approved workspace has a linked
/// worktree outside `/workspaces`.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-serving-{}", Uuid::new_v4()));
        let root = dir.join("root");
        let folders = [
            "/approved/.git/worktrees/linked",
            "/workspaces/project/nested",
            SIBLING,
            SCRATCH,
            LINKED,
        ];
        for folder in folders {
            fs::create_dir_all(root.join(&folder[1..])).unwrap();
        }
        let pointer = "gitdir: /approved/.git/worktrees/linked\n";
        fs::write(root.join(&LINKED[1..]).join(".git"), pointer).unwrap();
        let backlink = root.join("approved/.git/worktrees/linked/gitdir");
        fs::write(backlink, format!("{LINKED}/.git\n")).unwrap();
        fs::create_dir_all(dir.join("proc/40")).unwrap();
        symlink(&root, dir.join("proc/40/root")).unwrap();
        let state = dir.join("state");
        fs::create_dir_all(&state).unwrap();
        let binding = json!({"provider":"claude","native_installation":"nalgrove-claude-1","conversation":"template","workspace_id":"ws-1","root_ref":"r-1","root_fingerprint":"ab".repeat(32),"binding_scope":"claude_container","roles":["worker"],"capabilities":["full"]});
        let record = json!({"origin":ORIGIN,"installation":{"server_id":Uuid::new_v4(),"incarnation":Uuid::new_v4()},"ca_pem":null,"attestor_pkcs8":[1,2,3],"machine_credentials":{"generation":1},"workspaces":[{"path":APPROVED,"binding":binding}]});
        let file = state.join("machine.json");
        fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&state, Permissions::from_mode(0o700)).unwrap();
        Self { dir }
    }

    /// Point the provider's cwd at `path` in the container root.
    fn set_cwd(&self, path: &str) {
        let link = self.dir.join("proc/40/cwd");
        let _ = fs::remove_file(&link);
        symlink(path, link).unwrap();
    }

    /// Admit a channel whose provider runs in `cwd`, routed as the host routes it.
    fn channel(&self, cwd: &str, read_only: bool, sibling: bool) -> Serving {
        self.set_cwd(cwd);
        let issuer = Issuer {
            name: "synthetic".into(),
            container: "synthetic".into(),
            provider: ProviderKind::Claude,
            workspaces: vec![APPROVED.into()],
            codex_shared_app_server: false,
        };
        let proc = self.dir.join("proc");
        let cwd = fixture_cwd(&Process::new(&proc, 40)).unwrap();
        let routes = [Cwd::exact, Cwd::subdir, Cwd::linked, Cwd::fallback];
        let route = routes
            .into_iter()
            .find_map(|route| route(&cwd, &issuer).unwrap());
        let mut configured = vec![("synthetic".to_owned(), APPROVED.to_owned())];
        if sibling {
            configured.push(("other".into(), SIBLING.into()));
        }
        let channel = fake_channel(proc, issuer, read_only, configured);
        let store = MachineStore::open(&self.dir.join("state")).unwrap();
        (channel, route.unwrap(), Arc::new(store))
    }

    /// The tool names of the first `tools/list`, before any `tools/call`.
    async fn initial_tools(
        &self,
        serving: &Serving,
        host_can_capture: fn() -> bool,
    ) -> Vec<String> {
        let (issuers, registry) = (Issuers::new(&self.dir), Registry::default());
        let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
        let mut host = sessions(serving, (&issuers, &registry), supervisor, host_can_capture);
        let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}});
        let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
        let replies = exchange(&mut host, &[initialize, list]).await;
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        let names = tools.iter().filter_map(|tool| tool["name"].as_str());
        names.map(str::to_owned).collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.dir.join("state"), Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The host of `serving`, whose rechecks run on `supervisor`.
fn sessions<'a>(
    serving: &'a Serving,
    (issuers, registry): (&'a Issuers, &'a Registry),
    supervisor: Supervisor,
    host_can_capture: fn() -> bool,
) -> Sessions<'a> {
    Sessions {
        channel: &serving.0,
        workspace: &serving.1,
        store: &serving.2,
        issuers,
        registry,
        supervisor,
        claude: ClaudeCalls::default(),
        host_can_capture,
        read_cwd: fixture_cwd,
    }
}

/// The provider's cwd as its container sees it: the `/proc/40/cwd` link text, resolved
/// in the fixture root. `Cwd::read` takes the identity from the kernel's link instead.
fn fixture_cwd(process: &Process) -> Result<Cwd, Refusal> {
    let (root, path) = (process.root(), process.cwd()?);
    let identity = dir_identity(&root, &path).ok_or(Refusal::NoWorkspace)?;
    Ok(Cwd {
        root,
        dir: Directory { path, identity },
    })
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
        reconnected: false,
    })
}

/// Send `requests` to the provider's end of a served channel and read one reply each.
async fn exchange(host: &mut impl Host, requests: &[Value]) -> Vec<Value> {
    let ((mut client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    let provider = async move {
        for request in requests {
            let frame = format!("{request}\n");
            client.write_all(frame.as_bytes()).await.unwrap();
        }
        let mut lines = BufReader::new(replies).lines();
        let mut seen = Vec::new();
        while seen.len() < requests.len() {
            let line = lines.next_line().await.unwrap().expect("a reply line");
            seen.push(serde_json::from_str(&line).unwrap());
        }
        drop(client);
        seen
    };
    let (seen, served) = tokio::join!(provider, serve_io(host, (ORIGIN, false), input, output));
    served.unwrap();
    seen
}

fn catalog(tool: &str) -> Vec<Value> {
    vec![
        json!({"name":tool,"annotations":{"readOnlyHint":true}}),
        json!({"name":"work_source_capture","annotations":{"readOnlyHint":false}}),
    ]
}

fn remember_everywhere(store: &MachineStore, paths: &[&str], tools: &[Value]) {
    for path in paths {
        store.catalogs.remember(path, tools.to_vec());
    }
}

fn lists(tools: &[String], name: &str) -> bool {
    tools.iter().any(|tool| tool == name)
}

#[tokio::test]
async fn a_bindable_folder_lists_its_catalog_and_work_source_capture_before_any_call() {
    let fixture = Fixture::new();
    let serving = fixture.channel(FOLDER, false, false);
    assert!(!serving.1.repo_bound && !serving.0.is_dynamic());
    serving.2.catalogs.remember(FOLDER, catalog("folder_tool"));
    serving
        .2
        .catalogs
        .remember(APPROVED, catalog("approved_tool"));
    let tools = fixture.initial_tools(&serving, || true).await;
    for name in [
        "folder_tool",
        "work_source_capture",
        "project_workspace_bind",
    ] {
        assert!(lists(&tools, name), "{name}");
    }
    assert!(!lists(&tools, "approved_tool"));
    let tools = fixture.initial_tools(&serving, || false).await;
    assert!(!lists(&tools, "work_source_capture"));
}

#[tokio::test]
async fn a_bindable_folder_without_its_own_catalog_lists_the_approved_workspace_catalog() {
    let fixture = Fixture::new();
    let serving = fixture.channel(FOLDER, false, false);
    serving
        .2
        .catalogs
        .remember(APPROVED, catalog("approved_tool"));
    let tools = fixture.initial_tools(&serving, || true).await;
    assert!(lists(&tools, "approved_tool") && lists(&tools, "work_source_capture"));
}

#[tokio::test]
async fn read_only_channels_and_other_folders_list_no_work_source_capture() {
    let fixture = Fixture::new();
    let cases = [
        ("read-only bindable folder", FOLDER, true, false),
        ("read-only approved workspace", APPROVED, true, false),
        ("linked worktree outside /workspaces", LINKED, false, false),
        ("scratch folder outside /workspaces", SCRATCH, false, false),
        (
            "folder nested in a bindable folder",
            "/workspaces/project/nested",
            false,
            false,
        ),
        ("the /workspaces root", "/workspaces", false, false),
        ("folder that another issuer approved", SIBLING, false, true),
    ];
    for (label, cwd, read_only, sibling) in cases {
        let serving = fixture.channel(cwd, read_only, sibling);
        remember_everywhere(
            &serving.2,
            &[APPROVED, FOLDER, SIBLING, cwd],
            &catalog("tool"),
        );
        let tools = fixture.initial_tools(&serving, || true).await;
        assert!(lists(&tools, "tool"), "{label}");
        assert!(!lists(&tools, "work_source_capture"), "{label}");
    }
    let serving = fixture.channel(APPROVED, false, false);
    serving.2.catalogs.remember(APPROVED, catalog("tool"));
    let tools = fixture.initial_tools(&serving, || true).await;
    assert!(lists(&tools, "work_source_capture"));
}

#[tokio::test]
async fn a_bindable_folder_whose_cwd_moved_after_admission_lists_no_work_source_capture() {
    let fixture = Fixture::new();
    let serving = fixture.channel(FOLDER, false, false);
    serving.2.catalogs.remember(FOLDER, catalog("tool"));
    fixture.set_cwd(SCRATCH);
    let tools = fixture.initial_tools(&serving, || true).await;
    assert!(!lists(&tools, "work_source_capture"));
}

fn assert_catalog_mode(label: &str, read_only: bool, git_allowed: bool) {
    use checklist_cli_container_relay::CatalogMode;
    let expected = if !read_only && git_allowed {
        CatalogMode::Full
    } else {
        CatalogMode::PreserveCapture
    };
    assert_eq!(
        super::enrollment::catalog_mode(read_only, git_allowed),
        expected,
        "{label}"
    );
}

fn host_capture_probe(available: bool) -> fn() -> bool {
    if available { || true } else { || false }
}

#[tokio::test]
async fn stored_catalog_recovers_work_source_capture_for_capture_capable_channels_only() {
    let fixture = Fixture::new();
    let worker_without_capture = [
        json!({"name":"work_submit","annotations":{"readOnlyHint":false}}),
        json!({"name":"attachment_add","annotations":{"readOnlyHint":false}}),
        json!({"name":"task_get","annotations":{"readOnlyHint":true}}),
    ];
    for (label, cwd, read_only, sibling, host_can, expected) in [
        ("approved writable", APPROVED, false, false, true, true),
        ("bindable writable", FOLDER, false, false, true, true),
        ("no host git", APPROVED, false, false, false, false),
        ("read-only approved", APPROVED, true, false, true, false),
        ("read-only bindable", FOLDER, true, false, true, false),
        ("linked outside", LINKED, false, false, true, false),
        ("scratch outside", SCRATCH, false, false, true, false),
        ("sibling-approved folder", SIBLING, false, true, true, false),
    ] {
        let serving = fixture.channel(cwd, read_only, sibling);
        assert_catalog_mode(label, read_only, serving.1.git_capture_allowed());
        remember_everywhere(&serving.2, &[APPROVED, FOLDER], &worker_without_capture);
        let tools = fixture
            .initial_tools(&serving, host_capture_probe(host_can))
            .await;
        assert_eq!(lists(&tools, "work_source_capture"), expected, "{label}");
    }
}

#[tokio::test]
async fn restricted_stored_catalog_does_not_gain_work_source_capture() {
    let fixture = Fixture::new();
    let restricted = fixture.channel(APPROVED, false, false);
    restricted.2.catalogs.remember(
        APPROVED,
        vec![json!({"name":"task_get","annotations":{"readOnlyHint":true}})],
    );
    assert!(!lists(
        &fixture.initial_tools(&restricted, || true).await,
        "work_source_capture"
    ));
}

mod ended_tests;
mod proof_tests;
mod relay_tests;
mod verified_tests;
