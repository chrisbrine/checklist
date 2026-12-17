//! Preserve a native provider's stdio when the host retires an older shim binary.

#[cfg(not(test))]
use checklist_cli_container_host::shim::{self, Reply};
#[cfg(not(test))]
use std::{path::Path, process::ExitCode};

#[cfg(not(test))]
pub(super) fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    match shim::run(Path::new(shim::SOCKET))? {
        Reply::Admitted => Ok(ExitCode::SUCCESS),
        Reply::Upgrade(pin) => {
            #[cfg(target_os = "linux")]
            if let Some(error) = upgrade(&pin) {
                return Err(error.into());
            }
            #[cfg(not(target_os = "linux"))]
            let _ = pin;
            refuse("UNKNOWN_SHIM")
        }
        Reply::Refused(code) => refuse(&code),
    }
}

#[cfg(not(test))]
fn refuse(code: &str) -> Result<ExitCode, Box<dyn std::error::Error>> {
    eprintln!("Checklist container host refused this channel: {code}");
    eprintln!("Recovery: {}", recovery_guidance(code));
    Ok(ExitCode::FAILURE)
}

fn recovery_guidance(code: &str) -> &'static str {
    match code {
        "UNKNOWN_SHIM" => {
            "this running shim binary was retired and verified re-exec of /shared/bin/checklist could not complete; reload the provider MCP server or start a new conversation so the installed shim runs, then reconcile any interrupted write with command_status before retrying"
        }
        "UNKNOWN_PROCESS" => {
            "this process does not have an approved native provider parent (for example an unrelated shell); use Checklist tools through the provider's built-in MCP channel or run /shared/bin/checklist for read-only queries from an approved workspace"
        }
        "NO_WORKSPACE" => {
            "this directory is not a uniquely matched approved workspace or valid linked Git worktree; start the conversation inside an approved /workspaces/<slug> directory or valid linked worktree, or bind a top-level /workspaces/<slug> folder with project_workspace_bind"
        }
        "FOLDER_ROUTE_CHANGED" => {
            "the directory's approved, worktree, or dynamic binding changed since enrollment; start a new conversation in this directory so it enrolls on the current route"
        }
        "HOST_BUSY" => {
            "the container host reached its live channel limit; close idle sessions or retry once capacity is free"
        }
        "EXTRA_HOLDER" => {
            "another process holds this channel's stdio pipes; restart the provider conversation without wrapping or teeing stdio"
        }
        "WRONG_USER" | "WRONG_CONTAINER" | "UNKNOWN_CONTAINER" => {
            "this process is outside a configured Checklist agent container or user; run from an enrolled agent container"
        }
        _ => {
            "check checklist-container-host.service status, start a new native conversation if the channel ended, and reconcile any in-flight write with command_status before retrying"
        }
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn upgrade(pin: &str) -> Option<std::io::Error> {
    use std::{
        fs::{self, OpenOptions},
        os::unix::{fs::OpenOptionsExt, process::CommandExt},
        process::Command,
    };

    let running = fs::metadata("/proc/self/exe").ok()?;
    let installed = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open("/shared/bin/checklist")
        .ok()?;
    let candidate = installed.metadata().ok()?;
    if !can_replace(&running, &candidate) || !matches_pin(&installed, pin) {
        return None;
    }
    // Execute the checked inode with the same PID, parent, arguments, and stdio.
    // The host admits the replacement independently using its active hash pins.
    Some(
        Command::new(executable_fd(&installed))
            .args(std::env::args_os().skip(1))
            .exec(),
    )
}

#[cfg(target_os = "linux")]
fn matches_pin(mut file: &std::fs::File, pin: &str) -> bool {
    use std::io::Read;
    const LIMIT: u64 = 128 * 1024 * 1024;
    let mut input = file.by_ref().take(LIMIT + 1);
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = [0; 8192];
    loop {
        match input.read(&mut bytes) {
            Ok(0) => break,
            Ok(length) => digest.update(&bytes[..length]),
            Err(_) => return false,
        }
    }
    input.limit() > 0
        && digest
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            == pin
}

#[cfg(target_os = "linux")]
fn executable_fd(file: &std::fs::File) -> String {
    use std::os::fd::AsRawFd;

    format!("/proc/self/fd/{}", file.as_raw_fd())
}

#[cfg(target_os = "linux")]
fn can_replace(running: &std::fs::Metadata, candidate: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    let trusted = |metadata: &std::fs::Metadata| {
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0
    };
    trusted(running)
        && trusted(candidate)
        && (running.dev(), running.ino()) != (candidate.dev(), candidate.ino())
}

#[cfg(all(target_os = "linux", test))]
mod tests {
    use super::{can_replace, executable_fd, matches_pin};
    use std::{
        fs,
        io::Write,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    #[test]
    fn selects_a_different_protected_inode_only() {
        let first = fs::metadata("/bin/true").unwrap();
        let second = fs::metadata("/proc/version").unwrap();
        assert!(can_replace(&first, &second));
        assert!(!can_replace(&first, &first));
        let directory = fs::metadata("/bin").unwrap();
        assert!(!can_replace(&first, &directory));
    }

    #[test]
    fn the_open_executable_inherits_the_stdio_endpoints() {
        let executable = fs::File::open("/bin/cat").unwrap();
        let mut child = Command::new(executable_fd(&executable))
            .arg0("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"fixture frame\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"fixture frame\n");
    }

    #[test]
    fn execution_requires_the_authenticated_release_digest() {
        let executable = fs::File::open("/bin/cat").unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &fs::read("/bin/cat").unwrap());
        let pin: String = digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert!(matches_pin(&executable, &pin));
        let different = fs::File::open("/bin/cat").unwrap();
        assert!(!matches_pin(&different, &"0".repeat(64)));
    }
}

#[cfg(test)]
mod guidance_tests {
    use super::recovery_guidance;

    #[test]
    fn refusal_guidance_is_specific_and_actionable_for_shim_and_worktree_codes() {
        assert!(recovery_guidance("UNKNOWN_SHIM").contains("command_status"));
        assert!(recovery_guidance("UNKNOWN_SHIM").contains("/shared/bin/checklist"));
        assert!(recovery_guidance("UNKNOWN_PROCESS").contains("native provider"));
        assert!(recovery_guidance("NO_WORKSPACE").contains("linked Git worktree"));
        assert!(recovery_guidance("FOLDER_ROUTE_CHANGED").contains("new conversation"));
        assert!(recovery_guidance("OTHER_CODE").contains("command_status"));
    }
}
