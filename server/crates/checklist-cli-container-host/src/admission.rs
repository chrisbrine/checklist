//! Admit one shim connection: container, user, shim executable, provider parent, stdio holders.

use crate::{
    Refusal,
    container::{LiveContainer, resolve},
    procfs::{Process, Stat},
    unavailable,
};
use checklist_cli_native_proof::descriptor_holders::{HolderRule, Scope, is_refusal, verify_rules};
use std::{path::Path, time::Duration};

/// The time for one holder pass over all stdio objects of a channel.
const HOLDER_BUDGET: Duration = Duration::from_millis(750);

/// The provider kind that a configured executable path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// Gemini (Antigravity).
    Gemini,
}

impl ProviderKind {
    /// The container binding scope served for this provider.
    pub fn container_scope(self) -> &'static str {
        match self {
            Self::Claude => "claude_container",
            Self::Codex => "codex_container",
            Self::Gemini => "gemini_container",
        }
    }
}

/// Fixed host settings for admission.
pub struct Policy<'a> {
    /// The container user ID (1000 on Nalgrove).
    pub uid: u32,
    /// The container group ID (1000 on Nalgrove).
    pub gid: u32,
    /// Device and inode of each pinned root-owned shim file: the current release and
    /// at most one previous release.
    pub shims: &'a [(u64, u64)],
    /// Provider executable paths inside the containers and their kinds.
    pub providers: &'a [(&'a str, ProviderKind)],
}

/// An admitted connection. The host rechecks it before each dispatch.
#[derive(Debug, PartialEq, Eq)]
pub struct Admission<'a> {
    /// The container that holds both processes.
    pub container: &'a LiveContainer,
    /// The provider kind of the shim's parent.
    pub provider: ProviderKind,
    /// The shim PID and its pinned start time.
    pub shim: (i32, Stat),
    /// The provider PID and its pinned start time.
    pub parent: (i32, Stat),
}

/// Check the shim `pid` (from `SO_PEERCRED`) and its parent against the live containers.
pub fn admit<'a>(
    proc: &Path,
    policy: &Policy<'_>,
    live: &'a [LiveContainer],
    pid: i32,
) -> Result<Admission<'a>, Refusal> {
    let (container, shim_stat) = admit_shim(proc, policy, live, pid, false)?;
    let parent = Process::new(proc, shim_stat.ppid);
    let parent_stat = parent.stat()?;
    if resolve(&parent, live)? != container || !parent.has_user((policy.uid, policy.gid))? {
        return Err(Refusal::UnknownProcess);
    }
    let exe = parent.exe()?;
    let provider = policy
        .providers
        .iter()
        .find_map(|(path, kind)| (*path == exe).then_some(*kind))
        .ok_or(Refusal::UnknownProcess)?;
    finish_admission(
        proc,
        container,
        provider,
        (pid, shim_stat),
        (shim_stat.ppid, parent_stat),
    )
}

/// Admit a read-only CLI shim process in a configured container without requiring a
/// provider parent process. Container, real+effective user/group, pinned shim executable
/// and stdio holder checks remain enforced; the shim itself is the sole peer end of its
/// stdio socket pair.
pub fn admit_read_only<'a>(
    proc: &Path,
    policy: &Policy<'_>,
    live: &'a [LiveContainer],
    pid: i32,
) -> Result<Admission<'a>, Refusal> {
    let (container, shim_stat) = admit_shim(proc, policy, live, pid, true)?;
    finish_admission(
        proc,
        container,
        ProviderKind::Claude,
        (pid, shim_stat),
        (pid, shim_stat),
    )
}

const MAX_ANCESTOR_HOPS: usize = 16;

impl Policy<'_> {
    /// Admit a pinned CLI shim whose ancestor process (within `MAX_ANCESTOR_HOPS` in the
    /// same container and uid/gid) is a configured provider executable (`CL-751`).
    pub fn admit_ancestor<'a>(
        &self,
        proc: &Path,
        live: &'a [LiveContainer],
        pid: i32,
    ) -> Result<Admission<'a>, Refusal> {
        let (container, shim_stat) = admit_shim(proc, self, live, pid, true)?;
        let (parent_pid, parent_stat, provider) =
            find_provider_ancestor(proc, self, live, container, shim_stat.ppid)?;
        finish_admission(
            proc,
            container,
            provider,
            (pid, shim_stat),
            (parent_pid, parent_stat),
        )
    }
}

fn finish_admission<'a>(
    proc: &Path,
    container: &'a LiveContainer,
    provider: ProviderKind,
    shim: (i32, Stat),
    parent: (i32, Stat),
) -> Result<Admission<'a>, Refusal> {
    let admission = Admission {
        container,
        provider,
        shim,
        parent,
    };
    admission.recheck(proc)?;
    Ok(admission)
}

fn find_provider_ancestor(
    proc: &Path,
    policy: &Policy<'_>,
    live: &[LiveContainer],
    container: &LiveContainer,
    start_pid: i32,
) -> Result<(i32, Stat, ProviderKind), Refusal> {
    let mut current = start_pid;
    for _ in 0..MAX_ANCESTOR_HOPS {
        if current <= 1 {
            break;
        }
        let ancestor = Process::new(proc, current);
        let stat = ancestor.stat()?;
        if resolve(&ancestor, live)? != container || !ancestor.has_user((policy.uid, policy.gid))? {
            return Err(Refusal::UnknownProcess);
        }
        let exe = ancestor.exe()?;
        if let Some(provider) = policy
            .providers
            .iter()
            .find_map(|(path, kind)| (*path == exe).then_some(*kind))
        {
            return Ok((current, stat, provider));
        }
        if stat.ppid == current {
            break;
        }
        current = stat.ppid;
    }
    Err(Refusal::UnknownProcess)
}

fn admit_shim<'a>(
    proc: &Path,
    policy: &Policy<'_>,
    live: &'a [LiveContainer],
    pid: i32,
    check_group: bool,
) -> Result<(&'a LiveContainer, Stat), Refusal> {
    let shim = Process::new(proc, pid);
    let container = resolve(&shim, live)?;
    let user_ok = if check_group {
        shim.has_user((policy.uid, policy.gid))?
    } else {
        shim.uid()? == policy.uid
    };
    if !user_ok {
        return Err(Refusal::WrongUser);
    }
    if !policy.shims.contains(&shim.exe_identity()?) {
        return Err(Refusal::UnknownShim);
    }
    Ok((container, shim.stat()?))
}

impl Admission<'_> {
    /// Both pinned processes still run with the same start time.
    pub fn recheck(&self, proc: &Path) -> Result<(), Refusal> {
        let same = |(pid, stat): (i32, Stat)| Process::new(proc, pid).stat().map(|now| now == stat);
        if same(self.shim)? && same(self.parent)? {
            Ok(())
        } else {
            Err(Refusal::UnknownProcess)
        }
    }

    /// Check every stdio object of a channel in one holder pass over `scope`, the PIDs
    /// of the container and the host (see `container::members`): a pipe only by the
    /// provider (required), the shim and the host; a shim socket `local` only by the
    /// shim (required), the provider and the host; its connected `peer` endpoint only
    /// by the provider (required).
    pub fn verify_links(
        &self,
        proc: &Path,
        scope: &[i32],
        links: &[Link],
        host: i32,
    ) -> Result<(), Refusal> {
        let shared = [self.parent.0, self.shim.0, host];
        let provider = [self.parent.0];
        let pids = (self.shim.0, self.parent.0);
        let rules: Vec<HolderRule<'_>> = links
            .iter()
            .flat_map(|link| link.rules(&shared, &provider, pids))
            .collect();
        verify_rules(proc, &Scope::Only(scope), &rules, HOLDER_BUDGET).map_err(holder_refusal)?;
        self.recheck(proc)
    }
}

/// One stdio object of a channel, as descriptor link text.
#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// A pipe, for example `pipe:[9]`.
    Pipe(String),
    /// The shim's socket (`socket:[7]`) and its connected peer endpoint (`socket:[8]`).
    Socket {
        /// The shim's own end.
        local: String,
        /// The connected end that the provider holds.
        peer: String,
    },
}

impl Link {
    /// `shared` may hold a pipe or the shim's socket; only `provider` may hold the peer.
    fn rules<'a>(
        &'a self,
        shared: &'a [i32],
        provider: &'a [i32],
        (shim, parent): (i32, i32),
    ) -> Vec<HolderRule<'a>> {
        let rule = |link: &'a String, allowed, required| HolderRule {
            link,
            allowed,
            required,
        };
        match self {
            Self::Pipe(pipe) => vec![rule(pipe, shared, parent)],
            Self::Socket { local, peer } => {
                vec![rule(local, shared, shim), rule(peer, provider, parent)]
            }
        }
    }
}

/// Only a holder outside the rules (or a missing required holder) is `EXTRA_HOLDER`.
/// Any other error, for example a scan that ran out of time or an unreadable `/proc`
/// entry, is an operating error.
fn holder_refusal(error: std::io::Error) -> Refusal {
    if is_refusal(&error) {
        return Refusal::ExtraHolder;
    }
    unavailable(format_args!("holder check failed: {error}"))
}

#[cfg(test)]
mod tests;
