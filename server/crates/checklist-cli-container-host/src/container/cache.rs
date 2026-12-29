use super::{LiveContainer, Process, Refusal, docker_id, private_namespaces};
use checklist_cli_container_relay::docker::{docker_inspect, parse_inspect};
use checklist_cli_native_proof::mount_path::SnapshotCache;
use std::{io, path::Path, time::Duration};

const CONTAINER_CACHE_TTL: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct CachedEntry {
    container: LiveContainer,
    init_pid: i32,
}

#[derive(Default)]
pub(crate) struct ContainerCache(SnapshotCache<CachedEntry>);

impl ContainerCache {
    pub(crate) fn live_containers(
        &self,
        proc: &Path,
        names: &[&str],
        peer_pid: Option<i32>,
    ) -> Result<Vec<LiveContainer>, Refusal> {
        let peer_id = peer_pid
            .and_then(|pid| Process::new(proc, pid).cgroup().ok())
            .and_then(|cg| docker_id(&cg).map(str::to_owned));
        let entries = self.0.get_or_refresh(
            CONTAINER_CACHE_TTL,
            names,
            peer_id.as_deref(),
            |e| entry_valid(proc, e),
            || inspect_entries(proc, names),
        )?;
        Ok(entries.into_iter().map(|e| e.container).collect())
    }
}

fn entry_valid(proc: &Path, e: &CachedEntry) -> bool {
    namespaces(&Process::new(proc, e.init_pid)).is_ok_and(|(p, m, n)| {
        p == e.container.pid_namespace
            && m == e.container.mount_namespace
            && n == e.container.net_namespace
    })
}

fn inspect_entries(proc: &Path, names: &[&str]) -> Result<Vec<(String, CachedEntry)>, Refusal> {
    let out = docker_inspect("{{.Name}} {{.Id}} {{.State.Pid}} {{.State.Running}}", names)?;
    let text = String::from_utf8_lossy(&out);
    let mut live = Vec::new();
    for (name, id, init_pid) in text.lines().filter_map(parse_inspect) {
        let Some(&name) = names.iter().find(|c| **c == name) else {
            continue;
        };
        match namespaces(&Process::new(proc, init_pid)) {
            Ok((pid_namespace, mount_namespace, net_namespace)) => {
                let container = LiveContainer {
                    name: name.to_owned(),
                    id: id.clone(),
                    pid_namespace,
                    mount_namespace,
                    net_namespace,
                };
                live.push((id, CachedEntry { container, init_pid }));
            }
            Err(e) => eprintln!("checklist-container-host: container {name} skipped: {e}"),
        }
    }
    let host = Process::new(proc, std::process::id().cast_signed()).namespace("pid")?;
    let kept = private_namespaces(
        &host,
        live.iter().map(|(_, e)| e.container.clone()).collect(),
    );
    Ok(live
        .into_iter()
        .filter(|(id, _)| kept.iter().any(|c| &c.id == id))
        .collect())
}

fn namespaces(init: &Process) -> io::Result<(String, String, String)> {
    Ok((
        init.namespace("pid")?,
        init.namespace("mnt")?,
        init.namespace("net")?,
    ))
}
