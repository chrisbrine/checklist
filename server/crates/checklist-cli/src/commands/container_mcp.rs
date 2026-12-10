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
    Ok(ExitCode::FAILURE)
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
