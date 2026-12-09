//! Read one process's kernel identity from a `/proc` style tree.
//!
//! Tests use a fake tree. The host uses the host `/proc`, where every container
//! process is visible with its host PID.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// One process directory in a `/proc` tree.
pub struct Process {
    dir: PathBuf,
    /// The host PID.
    pub pid: i32,
}

/// Values from `/proc/<pid>/stat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    /// The parent PID.
    pub ppid: i32,
    /// The start time in clock ticks after boot. It pins the PID against reuse.
    pub start: u64,
}

impl Process {
    /// The process `pid` under the tree `proc`.
    pub fn new(proc: &Path, pid: i32) -> Self {
        Self {
            dir: proc.join(pid.to_string()),
            pid,
        }
    }

    /// The parent PID and start time.
    pub fn stat(&self) -> io::Result<Stat> {
        parse_stat(&fs::read_to_string(self.dir.join("stat"))?).ok_or_else(malformed)
    }

    /// The real user ID from `status`.
    pub fn uid(&self) -> io::Result<u32> {
        self.real_id("Uid:")
    }

    /// The real group ID from `status`.
    pub fn gid(&self) -> io::Result<u32> {
        self.real_id("Gid:")
    }

    fn real_id(&self, field: &str) -> io::Result<u32> {
        let status = fs::read_to_string(self.dir.join("status"))?;
        status
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .and_then(|ids| ids.split_whitespace().next())
            .and_then(|id| id.parse().ok())
            .ok_or_else(malformed)
    }

    /// The unified (cgroup v2) path, for example `/system.slice/docker-<id>.scope`.
    pub fn cgroup(&self) -> io::Result<String> {
        let text = fs::read_to_string(self.dir.join("cgroup"))?;
        let mut lines = text.lines();
        let path = lines.next().and_then(|line| line.strip_prefix("0::"));
        match (path, lines.next()) {
            (Some(path), None) => Ok(path.to_owned()),
            _ => Err(malformed()),
        }
    }

    /// The namespace link text, for example `pid:[4026532001]`.
    pub fn namespace(&self, kind: &str) -> io::Result<String> {
        link_text(&self.dir.join("ns").join(kind))
    }

    /// The executable path as the process sees it inside its own root.
    pub fn exe(&self) -> io::Result<String> {
        link_text(&self.dir.join("exe"))
    }

    /// The executable's device and inode (the kernel resolves the link to the open file).
    pub fn exe_identity(&self) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(self.dir.join("exe"))?;
        Ok((metadata.dev(), metadata.ino()))
    }

    /// The working directory as the process sees it inside its own root.
    pub fn cwd(&self) -> io::Result<String> {
        link_text(&self.dir.join("cwd"))
    }

    /// The path of the process root directory, for contained opens.
    pub fn root(&self) -> PathBuf {
        self.dir.join("root")
    }

    /// The target text of each open descriptor. A descriptor closed during the scan is skipped.
    pub fn descriptor_targets(&self) -> io::Result<Vec<String>> {
        fs::read_dir(self.dir.join("fd"))?
            .map(|entry| entry.and_then(|entry| link_text(&entry.path())))
            .filter(
                |target| !matches!(target, Err(error) if error.kind() == io::ErrorKind::NotFound),
            )
            .collect()
    }

    /// One variable from `environ`. The caller asks only for variables it needs.
    pub fn environment(&self, name: &str) -> io::Result<Option<String>> {
        let environ = fs::read(self.dir.join("environ"))?;
        let prefix = format!("{name}=");
        Ok(environ
            .split(|byte| *byte == 0)
            .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
            .map(|value| String::from_utf8_lossy(value).into_owned()))
    }
}

/// Parse the fields after the command name, which can hold spaces and parentheses.
fn parse_stat(text: &str) -> Option<Stat> {
    let fields: Vec<&str> = text
        .get(text.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    Some(Stat {
        ppid: fields.get(1)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

/// The PID in one `/proc/self/fdinfo/<pidfd>` text. A pidfd of an ended process reads `-1`.
pub fn fdinfo_pid(text: &str) -> Option<i32> {
    text.lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|pid| pid.trim().parse().ok())
        .filter(|pid| *pid > 0)
}

fn link_text(path: &Path) -> io::Result<String> {
    fs::read_link(path)?
        .into_os_string()
        .into_string()
        .map_err(|_| malformed())
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed process record")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_reads_parent_and_start_after_a_command_name_with_spaces() {
        let text = "41 (claude) x) S 40 41 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 777 1 1";
        assert_eq!(
            parse_stat(text),
            Some(Stat {
                ppid: 40,
                start: 777
            })
        );
        assert_eq!(parse_stat("41 (claude) S 40"), None);
    }

    #[test]
    fn fdinfo_names_the_pinned_pid_and_refuses_an_ended_process() {
        assert_eq!(
            fdinfo_pid("pos:\t0\nflags:\t02000002\nPid:\t4242\nNSpid:\t4242\t17\n"),
            Some(4242)
        );
        assert_eq!(fdinfo_pid("pos:\t0\nPid:\t-1\n"), None);
        assert_eq!(fdinfo_pid("pos:\t0\n"), None);
    }
}
