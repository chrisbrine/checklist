use super::refused;
use std::{fs, io};

// CAP_DAC_READ_SEARCH, CAP_KILL, CAP_SETGID, CAP_SETUID, CAP_SYS_PTRACE, CAP_SYS_ADMIN.
const UNIT_CAPS: u64 = (1 << 2) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 19) | (1 << 21);

pub(super) fn check_host() -> io::Result<()> {
    let status =
        fs::read_to_string("/proc/self/status").map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
    // SAFETY: geteuid has no preconditions.
    check(
        unsafe { libc::geteuid() },
        &status,
        checklist_cli_capture::probe_host_git,
    )
}

fn check(uid: u32, status: &str, probe_git: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let effective = status.lines().find_map(|line| {
        let bits = line.strip_prefix("CapEff:")?;
        u64::from_str_radix(bits.trim(), 16).ok()
    });
    if uid != 0 || effective.is_none_or(|caps| caps & UNIT_CAPS != UNIT_CAPS) {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    probe_git()
}

#[cfg(test)]
mod tests;
