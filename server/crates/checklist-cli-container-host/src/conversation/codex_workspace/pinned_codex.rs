//! Optional no-model smoke test for the pinned Codex native executable.

use super::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Case(PathBuf);

impl Case {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-codex-proof-{}", Uuid::new_v4()));
        for sub in ["a", "b", "codex"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Self(dir)
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct App {
    child: Child,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl App {
    fn start(case: &Case) -> Self {
        let binary = std::env::var_os("CHECKLIST_TEST_CODEX_NATIVE").expect("pinned Codex path");
        let mut child = Command::new(binary)
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(&case.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("CODEX_HOME", case.0.join("codex"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut app = Self {
            child,
            output,
            id: 0,
        };
        app.rpc("initialize", json!({"clientInfo":{"name":"fixture","version":"1"},"capabilities":{"experimentalApi":true}}));
        app.send(json!({"method":"initialized"}));
        app
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"id":self.id,"method":method,"params":params}));
        let frame = std::io::Read::by_ref(&mut self.output)
            .lines()
            .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
            .find(|frame| frame["id"] == self.id)
            .unwrap_or_else(|| panic!("Codex exited during {method}"));
        assert!(
            frame.get("error").is_none(),
            "{method} failed: {}",
            frame["error"]["code"]
        );
        frame["result"].clone()
    }

    fn send(&mut self, frame: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{frame}").unwrap();
    }

    fn start_thread(&mut self, cwd: &str) -> Uuid {
        let response = self.rpc("thread/start", json!({"cwd":cwd}));
        response["thread"]["id"].as_str().unwrap().parse().unwrap()
    }

    fn process(&self) -> Process {
        Process::new(Path::new("/proc"), self.child.id().cast_signed())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "requires Codex CLI 0.174.0 and a disposable container without network"]
fn pinned_app_server_proves_materialized_threads() {
    let case = Case::new();
    let mut app = App::start(&case);
    let roots = ["a", "b"].map(|root| case.0.join(root).to_str().unwrap().to_owned());
    let threads = roots.each_ref().map(|root| app.start_thread(root));
    let process = app.process();
    assert!(process.codex_shared_parent().unwrap());
    for (thread, root) in threads.into_iter().zip(&roots) {
        assert_eq!(
            prove(&process, thread, &[root]),
            Err(Refusal::CodexRolloutMissing)
        );
        app.rpc(
            "thread/shellCommand",
            json!({"threadId":thread.to_string(),"command":"/usr/bin/true"}),
        );
        wait_for_rollout(&process, thread, root);
    }
    assert_eq!(
        prove(&process, threads[0], &[&roots[1]]),
        Err(Refusal::CodexWorkspaceMismatch)
    );
    assert_eq!(
        prove(&process, threads[1], &[&roots[0]]),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

fn wait_for_rollout(process: &Process, thread: Uuid, root: &str) {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let observed = prove(process, thread, &[root]);
        if observed == Ok(()) {
            return;
        }
        assert!(Instant::now() < until, "rollout proof: {observed:?}");
        thread::sleep(Duration::from_millis(20));
    }
}
