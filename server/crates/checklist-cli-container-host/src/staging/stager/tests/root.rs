use super::*;
use crate::machine::tests::signing::{PROJECT, admission, envelope, signature};
use std::{
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Child, Command},
    time::Duration,
};

const USER: u32 = 1000;
const FIXTURE: &str = "CHECKLIST_STEP4_CAPTURE_FIXTURE";

struct Provider(Child);

impl Drop for Provider {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("cl-step4-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn repository(&self) -> PathBuf {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o777)).unwrap();
        let repo = self.0.join("repo");
        let cmd = "mkdir \"$1\" && cd \"$1\" && git init -q && echo tracked > tracked.txt \
                   && git add tracked.txt && chmod -R a+rwX .";
        let status = Command::new("/bin/sh")
            .args(["-c", cmd, "fixture"])
            .arg(&repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .uid(USER)
            .gid(USER)
            .status()
            .unwrap();
        assert!(status.success());
        repo
    }

    fn docker_fixture(&self) {
        let docker = self.0.join("docker");
        fs::write(&docker, concat!(
            "#!/bin/sh\n",
            "[ \"$*\" = 'inspect --type container --format {{json .Mounts}} step4-fixture' ] || exit 1\n",
            "echo '[{\"Type\":\"bind\",\"Source\":\"/tmp\",\"Destination\":\"/tmp\"}]'\n",
        )).unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn stager_for(provider: &Provider, repo: &std::path::Path, store: Arc<MachineStore>) -> Stager {
    let proc = PathBuf::from("/proc");
    let pid = provider.0.id().cast_signed();
    let stat = Process::new(&proc, pid).stat().unwrap();
    let meta = fs::metadata(repo).unwrap();
    let binding = (repo.to_str().unwrap(), (meta.dev(), meta.ino()));
    Stager::new(
        proc,
        (pid, stat),
        "step4-fixture",
        binding,
        (USER, USER),
        store,
    )
    .unwrap()
}

#[test]
#[ignore = "needs root with the container host unit's capabilities and Landlock"]
fn stages_and_signs_through_the_container_stager() {
    if std::env::var_os(FIXTURE).is_some() {
        capture_and_sign();
        return;
    }
    let scratch = Scratch::new();
    scratch.docker_fixture();
    let status = Command::new("/proc/self/exe")
        .args([
            "--ignored",
            "--nocapture",
            "--exact",
            "staging::stager::tests::root::stages_and_signs_through_the_container_stager",
        ])
        .env(FIXTURE, "1")
        .env("PATH", format!("{}:/usr/bin:/bin", scratch.0.display()))
        .status()
        .unwrap();
    assert!(status.success());
}

fn capture_and_sign() {
    let scratch = Scratch::new();
    let provider = Provider(
        Command::new("/bin/sleep")
            .arg("30")
            .uid(USER)
            .gid(USER)
            .spawn()
            .unwrap(),
    );
    let (state, key) = issuer();
    let repo = scratch.repository();
    let store = Arc::new(state.open());
    let stager = stager_for(&provider, &repo, Arc::clone(&store));
    assert!(stager.git_capture_available());
    let deadline = Instant::now() + Duration::from_secs(20);
    let (file, capture) = stager.stage(&[], deadline).unwrap();
    assert_eq!(capture["git_path"], "/usr/bin/git");
    assert_eq!(capture["bytes"], file.metadata().unwrap().len());
    let (command, proof) = admission();
    let report = serde_json::json!({"capture": capture});
    let args = stager.sign(PROJECT, command, &proof, report).unwrap();
    key.verify(
        &envelope(&state, (command, &proof), &args, "2"),
        &signature(&args),
    )
    .unwrap();

    let foreign = scratch.0.join("foreign");
    fs::create_dir(&foreign).unwrap();
    let stager = stager_for(&provider, &foreign, store);
    let start = Instant::now();
    assert_eq!(
        stager.stage(&[], deadline).unwrap_err().to_string(),
        "SOURCE_CAPTURE_IN_PROGRESS"
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(file);
    assert_eq!(
        stager.stage(&[], deadline).unwrap_err().to_string(),
        "SOURCE_PATH_OUTSIDE_SCOPE"
    );
}
