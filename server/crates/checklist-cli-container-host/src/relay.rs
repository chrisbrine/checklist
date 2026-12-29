//! Delivery hints for this host's container sessions (`checklist-cli-container-relay`).

use crate::{container::docker_id, machine::Issuers, procfs::Process};
use checklist_cli_container_relay::{
    HintMachine, MachineSource, ProcessProbe, Registry, Serving, spawn,
};
use checklist_client::commands::Machine;
use std::{io, path::Path, sync::Arc};

/// One issuer's machine, read at each use, so a later pairing needs no restart.
struct IssuerMachine {
    issuers: Arc<Issuers>,
    issuer: String,
}

impl MachineSource for IssuerMachine {
    async fn machine(&self) -> io::Result<Option<Machine>> {
        match self.issuers.get(&self.issuer)? {
            Some(store) => store.machine().await.map(Some),
            None => Ok(None),
        }
    }

    async fn hint_machine(&self) -> io::Result<Option<HintMachine>> {
        match self.issuers.get(&self.issuer)? {
            Some(store) => store.hint_machine().await.map(Some),
            None => Ok(None),
        }
    }
}

/// Start one hint consumer for each configured issuer.
pub(crate) fn start(issuers: &Arc<Issuers>, names: &[&str], registry: &Registry, uid: u32) {
    for &issuer in names {
        let source = IssuerMachine {
            issuers: Arc::clone(issuers),
            issuer: issuer.to_owned(),
        };
        if let Err(error) = spawn(issuer, source, registry.clone(), HostProc(uid)) {
            eprintln!("checklist-container-host: issuer {issuer}: no hint consumer: {error}");
        }
    }
}

struct HostProc(u32);

impl ProcessProbe for HostProc {
    fn thread_id(&self, serving: &Serving) -> io::Result<Option<String>> {
        if !serving.t3_container {
            return Ok(None);
        }
        let process = Process::new(Path::new("/proc"), serving.provider_pid);
        check_process(&process, serving, self.0)?;
        let thread = process.environment("T3CODE_THREAD_ID")?;
        check_process(&process, serving, self.0)?;
        Ok(thread.filter(|thread| !thread.is_empty()))
    }

    fn container_uid(&self) -> u32 {
        self.0
    }
}

fn check_process(process: &Process, serving: &Serving, uid: u32) -> io::Result<()> {
    if process.stat()?.start != serving.provider_start
        || process.uid()? != uid
        || docker_id(&process.cgroup()?) != Some(serving.container_id.as_str())
    {
        return Err(io::Error::other("provider process changed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_cli_container_relay::Provider;
    use std::fs;

    #[test]
    fn refuses_another_container_with_the_same_provider_start_and_uid() {
        let root = std::env::temp_dir().join(format!("cl-relay-proc-{}", uuid::Uuid::new_v4()));
        let dir = root.join("41");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("stat"),
            "41 (p) S 40 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 777 1 1",
        )
        .unwrap();
        fs::write(dir.join("status"), "Uid:\t1000\t1000\t1000\t1000\n").unwrap();
        fs::write(
            dir.join("cgroup"),
            format!("0::/system.slice/docker-{}.scope\n", "a".repeat(64)),
        )
        .unwrap();
        let process = Process::new(&root, 41);
        let mut s = Serving {
            shim_pid: 42,
            provider_pid: 41,
            provider_start: 777,
            container_id: "a".repeat(64),
            t3_container: true,
            provider: Provider::Claude,
            generation: 1,
        };
        let matched = check_process(&process, &s, 1000);
        let wrong_uid = check_process(&process, &s, 2042);
        s.container_id = "b".repeat(64);
        let different = check_process(&process, &s, 1000);
        fs::remove_dir_all(&root).unwrap();
        assert!(matched.is_ok());
        assert_eq!(
            wrong_uid.unwrap_err().to_string(),
            "provider process changed"
        );
        assert_eq!(
            different.unwrap_err().to_string(),
            "provider process changed"
        );
        assert_eq!(HostProc(2042).container_uid(), 2042);
    }

    #[test]
    fn a_reused_pid_is_refused_and_other_containers_do_not_read_the_process() {
        let pid = std::process::id().cast_signed();
        let start = Process::new(Path::new("/proc"), pid).stat().unwrap().start + 1;
        let mut s = Serving {
            shim_pid: pid,
            provider_pid: pid,
            provider_start: start,
            container_id: "a".repeat(64),
            t3_container: true,
            provider: Provider::Claude,
            generation: 1,
        };
        let probe = HostProc(1000);
        assert!(probe.thread_id(&s).is_err());
        s.t3_container = false;
        assert_eq!(probe.thread_id(&s).unwrap(), None);
    }
}
