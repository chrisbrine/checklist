use super::proof_refused;
use std::{io, path::Path};

#[cfg(target_os = "linux")]
pub(super) enum ObservedCommand {
    Claude(uuid::Uuid),
    CodexAppServer,
    CodexExec(std::path::PathBuf),
}

#[cfg(target_os = "linux")]
impl ObservedCommand {
    pub(super) fn for_capture(capture: &super::observation::Capture) -> Self {
        use super::observation::Capture;
        match capture {
            Capture::ClaudeStream { launch_id, .. } => Self::Claude(*launch_id),
            Capture::CodexExec { workspace, .. } => Self::CodexExec(workspace.clone()),
            Capture::CodexAppServer { .. } | Capture::CodexAppServerRequest { .. } => {
                Self::CodexAppServer
            }
        }
    }

    pub(super) fn verify(&self, pid: i32) -> io::Result<()> {
        use std::io::Read;
        const LIMIT: u64 = 64 * 1024;
        let mut command = Vec::new();
        std::fs::File::open(format!("/proc/{pid}/cmdline"))?
            .take(LIMIT + 1)
            .read_to_end(&mut command)?;
        if command.len() as u64 > LIMIT {
            return Err(proof_refused());
        }
        match self {
            Self::Claude(id) => {
                checklist_cli_native_claude::cli::verify_launch_arguments(&command, *id)
            }
            Self::CodexAppServer => codex_arguments(&command, None),
            Self::CodexExec(workspace) => codex_arguments(&command, Some(workspace)),
        }
    }
}

fn codex_arguments(command: &[u8], workspace: Option<&Path>) -> io::Result<()> {
    let mut args = command.split(|byte| *byte == 0);
    if args.next().is_none_or(|executable| executable.is_empty()) {
        return Err(proof_refused());
    }
    let valid = match workspace {
        None => args.eq([b"app-server".as_slice(), b"--listen", b"stdio://", b""]),
        Some(workspace) => {
            use std::os::unix::ffi::OsStrExt;
            args.eq([
                b"exec".as_slice(),
                b"--json",
                b"--cd",
                workspace.as_os_str().as_bytes(),
                b"-",
                b"",
            ])
        }
    };
    if !valid {
        return Err(proof_refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_owned_input_requires_exact_launch_arguments() {
        let exec = b"/provider\0exec\0--json\0--cd\0/fixture/root\0-\0";
        assert!(codex_arguments(exec, Some(Path::new("/fixture/root"))).is_ok());
        assert!(codex_arguments(b"/provider\0app-server\0--listen\0stdio://\0", None).is_ok());
        assert!(codex_arguments(exec, None).is_err());
        assert!(codex_arguments(exec, Some(Path::new("/other/root"))).is_err());
        for args in [
            b"/provider\0exec\0--json\0--cd\0/fixture/root\0-".as_slice(),
            b"/provider\0exec\0--json\0--cd\0/fixture/root\0-\0extra\0",
            b"/provider\0exec\0resume\0--json\0--cd\0/fixture/root\0-\0",
            b"/provider\0app-server\0--listen\0tcp://127.0.0.1:1\0",
        ] {
            assert!(codex_arguments(args, Some(Path::new("/fixture/root"))).is_err());
            assert!(codex_arguments(args, None).is_err());
        }
    }
}
