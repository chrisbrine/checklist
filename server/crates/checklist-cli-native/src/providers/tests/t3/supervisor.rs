//! Tests for the T3 supervisor writer interlock and exec correlation.

use super::{Runtime, verification::BackingConversation};
use checklist_client::commands::{BrokerBinding, Digest};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::AsRawFd,
};
use uuid::Uuid;

struct ProviderExec {
    thread_id: String,
    environment_id: String,
    provider: String,
    provider_instance_id: String,
    provider_pid: i32,
    mcp_pid: i32,
    conversation: Uuid,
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
        return Err(io::Error::other("T3 host lease could not be verified"));
    }
    Ok(())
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
