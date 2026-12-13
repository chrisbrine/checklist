//! Docker facts that the container host reads: `docker inspect` with a deadline, its
//! output lines and the container ID of a Docker scope cgroup.

use std::{
    io::{self, Read},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The longest time one `docker inspect` call may take before the host ends it.
const INSPECT_LIMIT: Duration = Duration::from_secs(5);

/// Run `docker inspect` with `format` for `names` and return its output. A call that
/// takes longer than `INSPECT_LIMIT` is ended and refuses.
pub fn docker_inspect(format: &str, names: &[&str]) -> io::Result<Vec<u8>> {
    let mut child = Command::new("docker")
        .args(["inspect", "--type", "container", "--format"])
        .arg(format)
        .args(names)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    while child.try_wait()?.is_none() {
        if started.elapsed() > INSPECT_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "docker inspect took longer than 5 s",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_end(&mut output)?;
    }
    Ok(output)
}

/// Parse `/<name> <id> <pid> true`. A stopped container or a malformed line gives `None`.
pub fn parse_inspect(line: &str) -> Option<(String, String, i32)> {
    let mut fields = line.split_whitespace();
    let name = fields.next()?.strip_prefix('/')?;
    let id = fields.next().filter(|id| is_container_id(id))?;
    let pid = fields.next()?.parse().ok().filter(|pid| *pid > 0)?;
    (fields.next() == Some("true") && fields.next().is_none())
        .then(|| (name.to_owned(), id.to_owned(), pid))
}

/// The Docker ID in a systemd-driver cgroup path `/system.slice/docker-<id>.scope`.
/// The container ID of a Docker scope cgroup path.
pub fn docker_id(cgroup: &str) -> Option<&str> {
    cgroup
        .strip_prefix("/system.slice/docker-")
        .and_then(|rest| rest.strip_suffix(".scope"))
        .filter(|id| is_container_id(id))
}

fn is_container_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_id_comes_only_from_a_docker_scope_with_a_full_id() {
        let id = "a".repeat(64);
        assert_eq!(
            docker_id(&format!("/system.slice/docker-{id}.scope")),
            Some(id.as_str())
        );
        assert_eq!(docker_id(&format!("/user.slice/docker-{id}.scope")), None);
        assert_eq!(docker_id("/system.slice/docker-abc.scope"), None);
        assert_eq!(
            parse_inspect(&format!("/agent-claude-1 {id} 4242 true")),
            Some(("agent-claude-1".to_owned(), id.clone(), 4242))
        );
        assert_eq!(
            parse_inspect(&format!("/agent-claude-1 {id} 0 false")),
            None
        );
        assert_eq!(
            parse_inspect(&format!("agent-claude-1 {id} 4242 true")),
            None
        );
    }
}
