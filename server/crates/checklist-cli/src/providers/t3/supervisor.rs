//! Linux entry points for the machine host and the 6A provider broker. The
//! root supervisor owns the T3 deployment's writer interlock and exec capture.

use super::{
    BackingConversation, LaunchFence, Runtime, VerifiedThread, start_once, verify_backing,
};
use crate::providers::linux_broker::Supervisor;
use checklist_client::commands::{BrokerBinding, Digest, Machine};
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};
use tokio::net::UnixStream;
use uuid::Uuid;

/// Decoded only from an authenticated root control frame. The interlock is
/// shared with every writer of the stock runtime's target, including its
/// administrative ingress. An ordinary T3 installation has no such lease.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub runtime: Runtime,
    pub writer_interlock: PathBuf,
}

/// The broker's supervisor captures the thread ID from the stock T3 launch
/// environment/configuration as it starts this exact exclusive provider and
/// its direct MCP child. Never populate it from an MCP request or child env.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderExec {
    pub thread_id: String,
    pub environment_id: String,
    pub provider: String,
    pub provider_instance_id: String,
    pub provider_pid: i32,
    pub mcp_pid: i32,
    pub conversation: Uuid,
}

struct TargetFence<'a> {
    control: &'a UnixStream,
    target: Target,
    lock: File,
}

impl<'a> TargetFence<'a> {
    fn acquire(control: &'a UnixStream, target: Target) -> io::Result<Self> {
        live_supervisor(control)?;
        if !target.runtime.valid()
            || !trusted(&target.runtime.program)?.is_file()
            || !trusted(&target.writer_interlock)?.is_file()
        {
            return Err(unproved());
        }
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&target.writer_interlock)?;
        take_read_lease(
            &lock,
            Digest::canonical(&target.runtime).map_err(io::Error::other)?,
        )?;
        let fence = Self {
            control,
            target,
            lock,
        };
        fence.current().ok_or_else(unproved)?;
        Ok(fence)
    }
}

impl LaunchFence for TargetFence<'_> {
    fn current(&self) -> Option<&Runtime> {
        live_supervisor(self.control).ok()?;
        let lock = self.lock.metadata().ok()?;
        let named = trusted(&self.target.writer_interlock).ok()?;
        (lock.dev() == named.dev() && lock.ino() == named.ino()).then_some(&self.target.runtime)
    }
}

fn take_read_lease(lock: &File, target: Digest) -> io::Result<()> {
    // SAFETY: the open File owns this descriptor for the life of the guard.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The writer publishes this digest only after verifying the running stock
    // configuration. An older control frame must not cross a writer commit.
    let mut stored = Vec::new();
    lock.take(66).read_to_end(&mut stored)?;
    if stored.strip_suffix(b"\n").unwrap_or(&stored) != target.to_string().as_bytes() {
        return Err(unproved());
    }
    Ok(())
}

fn live_supervisor(control: &UnixStream) -> io::Result<()> {
    Supervisor::identify(control)?;
    let mut fd = libc::pollfd {
        fd: control.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: fd describes one open socket and the zero timeout never blocks.
    if unsafe { libc::poll(&mut fd, 1, 0) } != 0 {
        return Err(unproved());
    }
    Ok(())
}

fn trusted(path: &Path) -> io::Result<fs::Metadata> {
    if path.canonicalize()? != path {
        return Err(unproved());
    }
    for ancestor in path.ancestors() {
        let meta = fs::symlink_metadata(ancestor)?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.is_symlink() {
            return Err(unproved());
        }
    }
    fs::metadata(path)
}

fn unproved() -> io::Error {
    io::Error::other("T3 host lease could not be verified")
}

/// Called once by the machine dispatch on its authenticated root control
/// connection. A busy or missing interlock keeps the job on the server.
pub async fn start_on_machine(
    machine: &Machine,
    control: &UnixStream,
    target: Target,
) -> Result<(), Box<dyn std::error::Error>> {
    let guard = TargetFence::acquire(control, target)?;
    start_once(machine, Some(&guard)).await?;
    Ok(())
}

/// Called by the 6A broker after it validates the provider allocation and
/// before it serves MCP. `recheck` is its existing protected binding check;
/// the process IDs come from that verified launch and socket peer.
pub async fn verify_on_broker(
    control: &UnixStream,
    target: Target,
    binding: &BrokerBinding,
    pids: (i32, i32),
    captured: &ProviderExec,
    recheck: impl Fn() -> io::Result<()>,
) -> Option<VerifiedThread> {
    recheck().ok()?;
    let guard = TargetFence::acquire(control, target).ok()?;
    let source = correlate(guard.current()?, binding, pids, captured)?;
    let verified = verify_backing(&guard, binding, &source).await?;
    recheck().ok()?;
    Some(verified)
}

fn correlate(
    runtime: &Runtime,
    binding: &BrokerBinding,
    pids: (i32, i32),
    captured: &ProviderExec,
) -> Option<BackingConversation> {
    if pids.0 <= 1
        || pids.1 <= 1
        || pids.0 == pids.1
        || pids != (captured.provider_pid, captured.mcp_pid)
        || binding.conversation.parse::<Uuid>().ok()? != captured.conversation
        || captured.conversation.is_nil()
        || captured.environment_id != runtime.binding.environment_id
        || captured.provider != runtime.binding.provider
        || captured.provider != binding.provider
        || captured.provider_instance_id != runtime.binding.provider_instance_id
    {
        return None;
    }
    Some(BackingConversation {
        thread_id: captured.thread_id.clone(),
        binding_digest: Digest::canonical(&runtime.binding).ok()?,
        broker_binding_digest: Digest::canonical(binding).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t3::tests::{broker_binding, runtime};
    use std::{io::Write, os::fd::FromRawFd};

    #[test]
    fn supervisor_reader_excludes_writers_and_refuses_an_old_target() {
        // SAFETY: memfd_create returns a new descriptor with the given name.
        let fd =
            unsafe { libc::memfd_create(c"synthetic-t3-interlock".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: the successful memfd_create transferred ownership.
        let mut writer = unsafe { File::from_raw_fd(fd) };
        let path = format!("/proc/self/fd/{fd}");
        let digest = Digest::canonical(&runtime()).unwrap();
        writeln!(writer, "{digest}").unwrap();
        let exclusive = |file: &File, kind| {
            // SAFETY: the open File owns its descriptor for this nonblocking call.
            unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) }
        };
        assert_eq!(exclusive(&writer, libc::LOCK_EX), 0);
        assert!(take_read_lease(&File::open(&path).unwrap(), digest).is_err());
        assert_eq!(exclusive(&writer, libc::LOCK_UN), 0);
        assert!(
            take_read_lease(&File::open(&path).unwrap(), Digest::hash(b"old runtime")).is_err()
        );

        let reader = File::open(&path).unwrap();
        take_read_lease(&reader, digest).unwrap();
        assert_eq!(exclusive(&writer, libc::LOCK_EX), -1);
        assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
        drop(reader);
        assert_eq!(exclusive(&writer, libc::LOCK_EX), 0);
    }

    #[test]
    fn protected_stock_exec_must_match_both_verified_processes_and_the_conversation() {
        let mut runtime = runtime();
        let mut binding = broker_binding();
        let mut captured = ProviderExec {
            thread_id: "fixture-thread".into(),
            environment_id: runtime.binding.environment_id.clone(),
            provider: runtime.binding.provider.clone(),
            provider_instance_id: runtime.binding.provider_instance_id.clone(),
            provider_pid: 810,
            mcp_pid: 811,
            conversation: binding.conversation.parse().unwrap(),
        };
        for provider in ["codex", "claude"] {
            runtime.binding.provider = provider.into();
            binding.provider = provider.into();
            captured.provider = provider.into();
            assert!(correlate(&runtime, &binding, (810, 812), &captured).is_none());
            assert!(correlate(&runtime, &binding, (812, 811), &captured).is_none());
            assert_eq!(
                correlate(&runtime, &binding, (810, 811), &captured)
                    .unwrap()
                    .thread_id,
                "fixture-thread"
            );
        }
        binding.conversation = Uuid::new_v4().to_string();
        assert!(correlate(&runtime, &binding, (810, 811), &captured).is_none());
    }
}
