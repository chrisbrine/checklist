//! Map a peer process to one configured, live Fleet container.

use crate::{Refusal, procfs::Process};
pub use checklist_cli_container_relay::docker::docker_id;
use checklist_cli_container_relay::docker::{docker_inspect, parse_inspect};
use std::{
    io,
    path::{Path, PathBuf},
};

/// The live identity of one configured container, read for each connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveContainer {
    /// The configured container name, for example `agent-claude-1`.
    pub name: String,
    /// The full 64-hex Docker container ID.
    pub id: String,
    /// The PID namespace link text of the container's init process.
    pub pid_namespace: String,
    /// The mount namespace link text of the container's init process.
    pub mount_namespace: String,
    /// The network namespace link text of the container's init process.
    pub net_namespace: String,
}

/// Read the live ID and init PID of each named container with one `docker inspect` call.
/// A stopped or missing container is absent, and so is a container without a PID
/// namespace of its own.
pub fn inspect_all(proc: &Path, names: &[&str]) -> Result<Vec<LiveContainer>, Refusal> {
    let output = docker_inspect("{{.Name}} {{.Id}} {{.State.Pid}} {{.State.Running}}", names)?;
    // Docker prints the containers it found even when it exits 1 for a missing one.
    let text = String::from_utf8_lossy(&output);
    let mut live = Vec::new();
    for (name, id, pid) in text.lines().filter_map(parse_inspect) {
        let Some(name) = names.iter().find(|configured| **configured == name) else {
            continue;
        };
        // An init that ended during the read removes only its own container.
        match namespaces(&Process::new(proc, pid)) {
            Ok((pid_namespace, mount_namespace, net_namespace)) => live.push(LiveContainer {
                name: (*name).to_owned(),
                id,
                pid_namespace,
                mount_namespace,
                net_namespace,
            }),
            Err(error) => eprintln!("checklist-container-host: container {name} skipped: {error}"),
        }
    }
    let host = Process::new(proc, std::process::id().cast_signed()).namespace("pid")?;
    Ok(private_namespaces(&host, live))
}

fn namespaces(init: &Process) -> io::Result<(String, String, String)> {
    Ok((
        init.namespace("pid")?,
        init.namespace("mnt")?,
        init.namespace("net")?,
    ))
}

/// Keep only containers whose PID namespace is neither the host's nor another
/// configured container's. A shared namespace would let one container reach the
/// provider pipes of another through `/proc`.
fn private_namespaces(host: &str, live: Vec<LiveContainer>) -> Vec<LiveContainer> {
    let shared = |container: &LiveContainer| {
        container.pid_namespace == host
            || live
                .iter()
                .filter(|other| other.pid_namespace == container.pid_namespace)
                .count()
                > 1
    };
    let (refused, kept): (Vec<_>, Vec<_>) = live.iter().cloned().partition(shared);
    for container in &refused {
        eprintln!(
            "checklist-container-host: container {} shares a PID namespace; refused",
            container.name
        );
    }
    kept
}

/// The configured container that holds `process`, after cgroup and namespace checks.
pub fn resolve<'a>(
    process: &Process,
    live: &'a [LiveContainer],
) -> Result<&'a LiveContainer, Refusal> {
    let cgroup = process.cgroup()?;
    let id = docker_id(&cgroup).ok_or(Refusal::UnknownContainer)?;
    let container = live
        .iter()
        .find(|container| container.id == id)
        .ok_or(Refusal::UnknownContainer)?;
    if process.namespace("pid")? != container.pid_namespace
        || process.namespace("mnt")? != container.mount_namespace
    {
        return Err(Refusal::WrongContainer);
    }
    Ok(container)
}

/// The processes of `container`: every PID in the `cgroup.procs` of its Docker scope
/// under `cgroups` and of the scope's child cgroups, kept only while the process is
/// still in the container's PID namespace or still in that cgroup tree (a nested PID
/// namespace inside the container). A PID reused outside the container is dropped.
pub fn members(proc: &Path, cgroups: &Path, container: &LiveContainer) -> io::Result<Vec<i32>> {
    let scope = format!("/system.slice/docker-{}.scope", container.id);
    let top = cgroups.join(&scope[1..]);
    let (mut pids, mut pending) = (Vec::new(), vec![top.clone()]);
    while let Some(dir) = pending.pop() {
        // A child cgroup may go away during the walk; the scope itself may not.
        match cgroup_procs(&dir, &mut pids, &mut pending) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && dir != top => {}
            result => result?,
        }
    }
    pids.retain(|pid| still_member(&Process::new(proc, *pid), container, &scope));
    Ok(pids)
}

fn cgroup_procs(dir: &Path, pids: &mut Vec<i32>, pending: &mut Vec<PathBuf>) -> io::Result<()> {
    let listed = std::fs::read_to_string(dir.join("cgroup.procs"))?;
    pids.extend(listed.lines().filter_map(|line| line.parse::<i32>().ok()));
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            pending.push(entry.path());
        }
    }
    Ok(())
}

fn still_member(process: &Process, container: &LiveContainer, scope: &str) -> bool {
    process
        .namespace("pid")
        .is_ok_and(|namespace| namespace == container.pid_namespace)
        || process.cgroup().is_ok_and(|path| {
            path.strip_prefix(scope)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn container(name: &str, namespace: &str) -> LiveContainer {
        LiveContainer {
            name: name.to_owned(),
            id: "a".repeat(64),
            pid_namespace: namespace.to_owned(),
            mount_namespace: format!("mnt:[{name}]"),
            net_namespace: format!("net:[{name}]"),
        }
    }

    #[test]
    fn a_shared_pid_namespace_removes_the_container() {
        let live = vec![
            container("own", "pid:[2]"),
            container("host", "pid:[1]"),
            container("pair-a", "pid:[3]"),
            container("pair-b", "pid:[3]"),
        ];
        let kept = private_namespaces("pid:[1]", live);
        assert_eq!(kept, [container("own", "pid:[2]")]);
    }

    #[test]
    fn members_come_from_the_cgroup_tree_and_stay_in_the_container() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("cl-members-{}", uuid::Uuid::new_v4()));
        let id = "c".repeat(64);
        let scope = format!("/system.slice/docker-{id}.scope");
        let tree = root.join(format!("cg{scope}"));
        std::fs::create_dir_all(tree.join("child/empty")).unwrap();
        std::fs::write(tree.join("cgroup.procs"), "40\n41\n42\n").unwrap();
        std::fs::write(tree.join("child/cgroup.procs"), "43\n").unwrap();
        std::fs::write(tree.join("child/empty/cgroup.procs"), "").unwrap();
        // 41: a nested PID namespace inside the container; 42: a PID reused on the host;
        // 44: a process of the container's namespace that the cgroup tree does not list.
        let processes = [
            (40, "pid:[700]", scope.clone()),
            (41, "pid:[800]", format!("{scope}/child")),
            (42, "pid:[1]", "/system.slice/sshd.service".to_owned()),
            (43, "pid:[700]", format!("{scope}/child")),
            (44, "pid:[700]", scope.clone()),
        ];
        for (pid, namespace, cgroup) in processes {
            let dir = root.join(format!("proc/{pid}"));
            std::fs::create_dir_all(dir.join("ns")).unwrap();
            symlink(namespace, dir.join("ns/pid")).unwrap();
            std::fs::write(dir.join("cgroup"), format!("0::{cgroup}\n")).unwrap();
        }
        let mut live = container("own", "pid:[700]");
        live.id = id;
        let proc = root.join("proc");
        let mut found = members(&proc, &root.join("cg"), &live).unwrap();
        found.sort_unstable();
        std::fs::remove_dir_all(&tree).unwrap();
        let gone = members(&proc, &root.join("cg"), &live);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [40, 41, 43]);
        assert!(gone.is_err(), "an ended container has no scope");
    }

    /// Run as root on the target host with the container's init PID:
    /// `CL_MEASURE_INIT=<pid> ... --ignored --nocapture measure_container_scan`.
    #[test]
    #[ignore = "reads the real /proc and cgroup tree; a timing measure, not a check"]
    fn measure_container_scan() {
        use checklist_cli_native_proof::descriptor_holders::{HolderRule, Scope, verify_rules};
        let proc = Path::new("/proc");
        let init = std::env::var("CL_MEASURE_INIT").unwrap().parse().unwrap();
        let process = Process::new(proc, init);
        let mut live = container("measured", &process.namespace("pid").unwrap());
        live.id = docker_id(&process.cgroup().unwrap()).unwrap().to_owned();
        let links = ["pipe:[0]", "pipe:[1]", "socket:[0]", "socket:[1]"];
        let rules = links.map(|link| HolderRule {
            link,
            allowed: &[],
            required: 0,
        });
        for _ in 0..5 {
            let start = Instant::now();
            let mut pids = members(proc, Path::new("/sys/fs/cgroup"), &live).unwrap();
            let listed = start.elapsed();
            pids.push(std::process::id().cast_signed());
            let budget = Duration::from_secs(30);
            let result = verify_rules(proc, &Scope::Only(&pids), &rules, budget);
            let total = start.elapsed();
            eprintln!(
                "container scan: {} pids, list {listed:?}, total {total:?}, {result:?}",
                pids.len()
            );
        }
    }
}
