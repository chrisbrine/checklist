use super::{Account, refused};
use checklist_cli_native_claude::desktop::macos::{
    MacProcess, MacWorkspace, account_home, hardened_shim, live_cdhash, matches_peer, workspace,
};
use checklist_cli_native_proof::macos::{
    processes, signature,
    stdio::{Stdio as NativeStdio, Transport},
};
use serde_json::json;
use std::{
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tokio::process::Child;
use uuid::Uuid;

pub struct Launch {
    pub thread: Uuid,
    pub(super) provider: Provider,
    pub(super) account: Account,
}

#[derive(PartialEq, Eq)]
pub(super) struct Provider {
    pub process: MacProcess,
    pub binary: PathBuf,
    pub code_hash: [u8; 20],
    pub workspace: MacWorkspace,
}

impl Launch {
    pub fn workspace(&self) -> &MacWorkspace {
        &self.provider.workspace
    }

    pub fn stdio(
        &self,
        pid: i32,
        credentials: (u32, u32),
        started: (u64, u64),
        audit_token: &[u32; 8],
    ) -> io::Result<NativeStdio> {
        let child =
            MacProcess::read(pid.try_into().map_err(io::Error::other)?).ok_or_else(refused)?;
        let provider = &self.provider;
        if !matches_peer(audit_token, (pid, credentials, started), child)
            || !hardened_shim(pid)
            || !child.is_child_of(provider.process)
            || workspace(child.pid).as_ref() != Some(&provider.workspace)
        {
            return Err(refused());
        }
        let stdio = NativeStdio::observe(child.pid, provider.process.pid, Transport::Pipe)
            .map_err(|error| io::Error::other(format!("{}: {error}", refused())))?;
        if MacProcess::read(child.pid) != Some(child)
            || observe(provider.process.pid, &provider.binary, &self.account)? != *provider
        {
            return Err(refused());
        }
        Ok(stdio)
    }
}

pub(super) fn observe(pid: u32, binary: &Path, account: &Account) -> io::Result<Provider> {
    let process = MacProcess::read(pid).ok_or_else(refused)?;
    let cwd = workspace(pid).ok_or_else(refused)?;
    let raw = i32::try_from(pid).map_err(io::Error::other)?;
    if (process.parent, process.uid, process.gid) != (std::process::id(), account.uid, account.gid)
        || cwd.path != account.workspace
        || processes::executable(pid).as_deref() != Some(binary)
        || !hardened_shim(raw)
        || !signature::verifies(pid, binary, false)
    {
        return Err(refused());
    }
    let code_hash = live_cdhash(raw).ok_or_else(refused)?;
    if MacProcess::read(pid) != Some(process) || workspace(pid).as_ref() != Some(&cwd) {
        return Err(refused());
    }
    Ok(Provider {
        process,
        binary: binary.into(),
        code_hash,
        workspace: cwd,
    })
}

pub(super) fn spawn(
    account: &Account,
    binary: &Path,
    cli_path: &str,
    origin: &str,
) -> io::Result<Child> {
    if account.workspace.canonicalize()? != account.workspace {
        return Err(refused());
    }
    let home = account_home(account.uid).ok_or_else(refused)?;
    let override_entry = format!(
        "mcp_servers.checklist={{command={},args={},enabled_tools=[\"project_list\",\"task_list\"],tool_timeout_sec=60}}",
        json!(cli_path),
        json!(["--server", origin, "mcp", "--supervised"])
    );
    let mut command = Command::new(binary);
    command
        .args([
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--strict-config",
        ])
        .args([
            "--disable",
            "apps",
            "--disable",
            "plugins",
            "--disable",
            "hooks",
        ])
        .args(["--disable", "shell_tool", "--disable", "unified_exec"])
        .args(["--skip-git-repo-check", "--sandbox", "read-only", "--cd"])
        .arg(&account.workspace)
        .args([
            "-c",
            "approval_policy=\"never\"",
            "-c",
            &override_entry,
            "-",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .current_dir(&account.workspace)
        .uid(account.uid)
        .gid(account.gid)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (uid, gid) = (account.uid, account.gid);
    // SAFETY: the callback uses only async-signal-safe credential queries
    // and a fixed stack buffer after std has dropped the requested privileges.
    unsafe { command.pre_exec(move || verify_unprivileged(uid, gid)) };
    tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
}

fn verify_unprivileged(uid: u32, gid: u32) -> io::Result<()> {
    let mut groups = [0; 2];
    // SAFETY: these syscalls query only the current process. The groups
    // buffer accepts exactly two gid_t entries.
    let (user, effective_user, group, effective_group, count) = unsafe {
        (
            libc::getuid(),
            libc::geteuid(),
            libc::getgid(),
            libc::getegid(),
            libc::getgroups(2, groups.as_mut_ptr()),
        )
    };
    if (user, effective_user, group, effective_group) != (uid, uid, gid, gid)
        || !(count == 0 || (count == 1 && groups[0] == gid))
    {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    Ok(())
}
