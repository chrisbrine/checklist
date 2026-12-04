//! Diagnostic recognition only. A process relationship is not enrollment proof.

use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq)]
struct Generation {
    pid: u32,
    parent: u32,
    uid: u32,
    gid: u32,
    started: (u64, u64),
    executable: PathBuf,
}

pub fn launch_refusal(
    pid: i32,
    uid: u32,
    gid: u32,
    started: (u64, u64),
    executable: &std::path::Path,
) -> &'static str {
    let expected = inspect(pid as u32).filter(|shim| {
        (shim.uid, shim.gid, shim.started, shim.executable.as_path())
            == (uid, gid, started, executable)
    });
    if expected.as_ref().and_then(recognized_worker).is_some() {
        "Claude worker lineage verified; same-channel sealed proof, live UUID collision admission and native qualification are unavailable"
    } else {
        "protected Mac provider launch proof unavailable"
    }
}

fn recognized_worker(child: &Generation) -> Option<()> {
    let worker = inspect(child.parent)?;
    if !direct_worker(child, &worker)
        || !super::signature::verifies(worker.pid, &worker.executable, true)
        || inspect(child.pid).as_ref() != Some(child)
        || inspect(worker.pid).as_ref() != Some(&worker)
    {
        return None;
    }
    Some(())
}

fn direct_worker(child: &Generation, worker: &Generation) -> bool {
    child.parent == worker.pid
        && worker.pid > 1
        && worker.pid != child.pid
        && worker.uid != 0
        && worker.gid != 0
        && (child.uid, child.gid) == (worker.uid, worker.gid)
        && worker.started.0 != 0
        && worker.started <= child.started
        && worker
            .executable
            .file_name()
            .is_some_and(|name| name == "claude")
}

fn inspect(pid: u32) -> Option<Generation> {
    let info = super::processes::process_record(pid)?;
    if info.pbi_pid != pid || info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000 {
        return None;
    }
    Some(Generation {
        pid,
        parent: info.pbi_ppid,
        uid: info.pbi_uid,
        gid: info.pbi_gid,
        started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        executable: super::processes::executable(pid)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generation(pid: u32, parent: u32, seconds: u64, name: &str) -> Generation {
        Generation {
            pid,
            parent,
            uid: 501,
            gid: 20,
            started: (seconds, 0),
            executable: PathBuf::from(name),
        }
    }

    #[test]
    fn claude_lineage_requires_direct_same_owner_older_worker() {
        let child = generation(
            43,
            42,
            20,
            "/Applications/Checklist.app/Contents/MacOS/checklist",
        );
        let worker = generation(
            42,
            1,
            10,
            "/Applications/Claude.app/Contents/Resources/claude",
        );
        assert!(direct_worker(&child, &worker));
        for invalid in [
            Generation {
                pid: 44,
                ..worker.clone()
            },
            Generation {
                uid: 502,
                ..worker.clone()
            },
            Generation {
                gid: 21,
                ..worker.clone()
            },
            Generation {
                started: (21, 0),
                ..worker.clone()
            },
            Generation {
                started: (0, 0),
                ..worker.clone()
            },
            Generation {
                executable: "/tmp/codex".into(),
                ..worker.clone()
            },
        ] {
            assert!(!direct_worker(&child, &invalid));
        }
    }

    #[test]
    fn claude_lineage_rejects_reused_or_changed_shim_generation() {
        let mut child = generation(301, 300, 20, "/fixture/checklist");
        let worker = generation(300, 1, 10, "/fixture/claude");
        child.started = (1, 0);
        assert!(!direct_worker(&child, &worker));
    }
}
