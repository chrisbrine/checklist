use checklist_cli_capture::BoundWorkspace;
use checklist_cli_host::shim::supervised::CLI_PATH;
use checklist_client::commands::{BrokerBinding, Digest};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    os::{fd::AsFd, unix::process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const FRAME_LIMIT: u64 = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub user: (u32, u32),
    pub workspace: PathBuf,
    pub binding: BrokerBinding,
    pub path: String,
    pub limit: u64,
    pub budget_ms: u64,
}

pub(super) fn invoke(request: &Request) -> io::Result<(File, u64, String)> {
    let encoded = serde_json::to_vec(request).map_err(|_| refused())?;
    if encoded.len() as u64 > FRAME_LIMIT || request.budget_ms == 0 {
        return Err(refused());
    }
    let mut file = BoundWorkspace::staging_output()?;
    let mut command = Command::new(CLI_PATH);
    command
        .arg("mac-workspace-stage")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(file.try_clone()?)
        .stderr(Stdio::piped());
    let (uid, gid) = request.user;
    // SAFETY: this child calls only credential syscalls with copied IDs before exec.
    unsafe { command.pre_exec(move || drop_privileges(uid, gid)) };
    let mut child = command.spawn()?;
    if let Err(error) = child.stdin.take().ok_or_else(refused)?.write_all(&encoded) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err(refused());
    }
    let (size, hash): (u64, Digest) =
        serde_json::from_slice(&result.stderr).map_err(|_| refused())?;
    if size > request.limit || file.metadata()?.len() != size {
        return Err(refused());
    }
    file.rewind()?;
    Ok((file, size, hash.to_string()))
}

fn drop_privileges(uid: u32, gid: u32) -> io::Result<()> {
    if uid == 0 || gid == 0 {
        return Err(refused());
    }
    // SAFETY: group storage is live. This changes only the dedicated child.
    if unsafe { libc::setgroups(1, &gid) } != 0
        || unsafe { libc::setgid(gid) } != 0
        || unsafe { libc::setuid(uid) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn run() -> io::Result<()> {
    let mut bytes = Vec::new();
    io::stdin().take(FRAME_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FRAME_LIMIT {
        return Err(refused());
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| refused())?;
    let mut destination = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let report = capture(request, credential_ids(), &mut destination)?;
    serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other)
}

fn credential_ids() -> [(u32, u32); 2] {
    // SAFETY: these calls read current process credentials.
    unsafe {
        [
            (libc::getuid(), libc::getgid()),
            (libc::geteuid(), libc::getegid()),
        ]
    }
}

fn capture(
    request: Request,
    ids: [(u32, u32); 2],
    destination: &mut File,
) -> io::Result<(u64, String)> {
    if request.user.0 == 0 || request.user.1 == 0 || ids != [request.user; 2] {
        return Err(refused());
    }
    let start = Instant::now();
    let budget = Duration::from_millis(request.budget_ms.min(46_000));
    let root = BoundWorkspace::from_observed_root(&request.workspace, &request.binding)?;
    root.write_stage(&request.path, request.limit, destination, || {
        if start.elapsed() >= budget {
            Err(io::Error::other("SOURCE_CAPTURE_TIMEOUT"))
        } else {
            Ok(())
        }
    })
}

fn refused() -> io::Error {
    io::Error::other("FILE_ACCESS_REQUIRED")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Request {
        Request {
            user: (501, 20),
            workspace: "/fixture/unopened".into(),
            binding: BrokerBinding {
                provider: "codex".into(),
                native_installation: "fixture-installation".into(),
                conversation: "fixture-conversation".into(),
                subagent: None,
                parent_session: None,
                workspace_id: "fixture-workspace".into(),
                root_ref: "fixture-root".into(),
                root_fingerprint: Digest::hash(b"fixture"),
                binding_scope: "codex_desktop".into(),
                roles: ["worker".into()].into(),
                capabilities: Default::default(),
            },
            path: "fixture".into(),
            limit: 1024,
            budget_ms: 500,
        }
    }

    #[test]
    fn mac_supervisor_staging_requires_exact_nonroot_real_and_effective_credentials() {
        let mut file = BoundWorkspace::staging_output().unwrap();
        for ids in [
            [(0, 20), (0, 20)],
            [(501, 0), (501, 0)],
            [(502, 20), (502, 20)],
            [(501, 20), (501, 21)],
            [(501, 21), (501, 20)],
        ] {
            assert_eq!(
                capture(fixture(), ids, &mut file).unwrap_err().to_string(),
                "FILE_ACCESS_REQUIRED"
            );
        }
        assert_ne!(
            capture(fixture(), [(501, 20); 2], &mut file)
                .unwrap_err()
                .to_string(),
            "FILE_ACCESS_REQUIRED"
        );
        assert_eq!(file.metadata().unwrap().len(), 0);
    }
    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = PathBuf::from("/private/tmp")
                .join(format!("checklist-mac-stage-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn request(&self, path: &str) -> Request {
            use std::os::unix::fs::MetadataExt;
            let mut request = fixture();
            request.workspace = self.0.join("workspace");
            request.path = path.into();
            let metadata = request.workspace.metadata().unwrap();
            request.binding.root_fingerprint = Digest::canonical(&(
                "checklist-cli-workspace-v1",
                &request.binding.root_ref,
                metadata.dev().to_string(),
                metadata.ino().to_string(),
            ))
            .unwrap();
            request
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mac_supervisor_staging_writes_exact_attachment_and_icon_bytes() {
        use std::fs;
        let fixture = Fixture::new();
        let workspace = fixture.0.join("workspace");
        fs::create_dir(&workspace).unwrap();
        let icon = b"\x89PNG\r\n\x1a\n\0\x01\xff";
        let attachment = b"attachment\0\x01\xff\n";
        for (path, expected) in [
            ("icon.png", icon.as_slice()),
            ("note.txt", attachment.as_slice()),
        ] {
            fs::write(workspace.join(path), expected).unwrap();
            let mut output = BoundWorkspace::staging_output().unwrap();
            let result = capture(fixture.request(path), [(501, 20); 2], &mut output).unwrap();
            assert_eq!(
                result,
                (expected.len() as u64, Digest::hash(expected).to_string())
            );
            output.rewind().unwrap();
            let mut bytes = Vec::new();
            output.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, expected);
        }
    }

    #[test]
    fn mac_supervisor_staging_refuses_symlink_and_replaced_workspace_root() {
        use std::{fs, os::unix::fs::symlink};
        let fixture = Fixture::new();
        let workspace = fixture.0.join("workspace");
        fs::create_dir(&workspace).unwrap();
        let request = fixture.request("file");
        let mut through_link = fixture.request("file");
        let alias = fixture.0.join("alias");
        symlink(&workspace, &alias).unwrap();
        through_link.workspace = alias;
        let mut output = BoundWorkspace::staging_output().unwrap();
        assert!(capture(through_link, [(501, 20); 2], &mut output).is_err());
        fs::rename(&workspace, fixture.0.join("former")).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("file"), "different root").unwrap();
        assert!(capture(request, [(501, 20); 2], &mut output).is_err());
        assert_eq!(output.metadata().unwrap().len(), 0);
    }
}
