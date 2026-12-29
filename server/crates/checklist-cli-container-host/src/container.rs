//! Map a peer process to one configured, live Fleet container.

use crate::{Refusal, procfs::Process};
pub use checklist_cli_container_relay::docker::docker_id;
#[cfg(target_os = "linux")]
mod cache;
#[cfg(target_os = "linux")]
pub(crate) use cache::ContainerCache;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveContainer {
    pub name: String,
    pub id: String,
    pub pid_namespace: String,
    pub mount_namespace: String,
    pub net_namespace: String,
}

#[cfg(any(target_os = "linux", test))]
fn private_namespaces(host: &str, live: Vec<LiveContainer>) -> Vec<LiveContainer> {
    let shared = |c: &LiveContainer| {
        c.pid_namespace == host
            || live.iter().filter(|o| o.pid_namespace == c.pid_namespace).nth(1).is_some()
    };
    let (refused, kept): (Vec<_>, Vec<_>) = live.iter().cloned().partition(shared);
    for c in &refused {
        eprintln!(
            "checklist-container-host: container {} shares a PID namespace; refused",
            c.name
        );
    }
    kept
}

pub fn resolve<'a>(
    process: &Process,
    live: &'a [LiveContainer],
) -> Result<&'a LiveContainer, Refusal> {
    let cg = process.cgroup()?;
    let id = docker_id(&cg).ok_or(Refusal::UnknownContainer)?;
    let c = live
        .iter()
        .find(|c| c.id == id)
        .ok_or(Refusal::UnknownContainer)?;
    if process.namespace("pid")? != c.pid_namespace
        || process.namespace("mnt")? != c.mount_namespace
    {
        return Err(Refusal::WrongContainer);
    }
    Ok(c)
}

pub fn members(proc: &Path, cgroups: &Path, container: &LiveContainer) -> io::Result<Vec<i32>> {
    let scope = format!("/system.slice/docker-{}.scope", container.id);
    let top = cgroups.join(&scope[1..]);
    let (mut pids, mut pending) = (Vec::new(), vec![top.clone()]);
    while let Some(dir) = pending.pop() {
        match cgroup_procs(&dir, &mut pids, &mut pending) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && dir != top => {}
            result => result?,
        }
    }
    pids.retain(|pid| still_member(&Process::new(proc, *pid), container, &scope));
    Ok(pids)
}

fn cgroup_procs(dir: &Path, pids: &mut Vec<i32>, pending: &mut Vec<PathBuf>) -> io::Result<()> {
    let listed = std::fs::read_to_string(dir.join("cgroup.procs"))?;
    pids.extend(listed.lines().filter_map(|l| l.parse::<i32>().ok()));
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            pending.push(entry.path());
        }
    }
    Ok(())
}

fn still_member(process: &Process, container: &LiveContainer, scope: &str) -> bool {
    let in_scope = |p: String| {
        p.strip_prefix(scope)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    };
    process
        .namespace("pid")
        .is_ok_and(|ns| ns == container.pid_namespace)
        || process.cgroup().is_ok_and(in_scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn container(name: &str, ns: &str) -> LiveContainer {
        LiveContainer {
            name: name.to_owned(),
            id: "a".repeat(64),
            pid_namespace: ns.to_owned(),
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
        assert_eq!(
            private_namespaces("pid:[1]", live),
            [container("own", "pid:[2]")]
        );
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
        for (pid, ns, cg) in [
            (40, "pid:[700]", scope.clone()),
            (41, "pid:[800]", format!("{scope}/child")),
            (42, "pid:[1]", "/system.slice/sshd.service".to_owned()),
            (43, "pid:[700]", format!("{scope}/child")),
            (44, "pid:[700]", scope.clone()),
        ] {
            let dir = root.join(format!("proc/{pid}"));
            std::fs::create_dir_all(dir.join("ns")).unwrap();
            symlink(ns, dir.join("ns/pid")).unwrap();
            std::fs::write(dir.join("cgroup"), format!("0::{cg}\n")).unwrap();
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
        assert!(gone.is_err());
    }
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
            let r = verify_rules(proc, &Scope::Only(&pids), &rules, Duration::from_secs(30));
            eprintln!(
                "container scan: {} pids, list {listed:?}, total {:?}, {r:?}",
                pids.len(),
                start.elapsed()
            );
        }
    }
}
