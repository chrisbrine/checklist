use checklist_cli_native_proof::macos::signature::verified_pid_hash;
use std::ffi::c_void;

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: libc::c_uint, out: *mut c_void, size: libc::size_t) -> i32;
}

#[derive(Clone, Copy)]
pub(super) enum ClaudeImage {
    Worker,
    Helper,
    Desktop,
}

pub(super) fn claude_hash(pid: u32, image: ClaudeImage) -> Option<[u8; 20]> {
    let requirement = match image {
        ClaudeImage::Worker => {
            r#"anchor apple generic and identifier "com.anthropic.claude-code" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#
        }
        ClaudeImage::Helper => {
            r#"anchor apple generic and certificate leaf[subject.OU] = "Q6L2SF6YDW""#
        }
        ClaudeImage::Desktop => {
            r#"anchor apple generic and identifier "com.anthropic.claudefordesktop" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#
        }
    };
    verified_pid_hash(pid, requirement)
}

pub fn hardened_shim(pid: i32) -> bool {
    const CS_OPS_STATUS: u32 = 0;
    const CS_RUNTIME: u32 = 0x10000;
    const CS_GET_TASK_ALLOW: u32 = 0x4;
    let mut flags = 0_u32;
    // SAFETY: CS_OPS_STATUS writes a u32 to the given output buffer.
    let status = unsafe {
        csops(
            pid,
            CS_OPS_STATUS,
            (&raw mut flags).cast(),
            size_of_val(&flags),
        )
    };
    status == 0 && flags & (CS_RUNTIME | CS_GET_TASK_ALLOW) == CS_RUNTIME
}

/// Read the code-directory hash of the live image after signature validation.
pub fn live_cdhash(pid: i32) -> Option<[u8; 20]> {
    const CS_OPS_CDHASH: u32 = 5;
    let mut hash = [0; 20];
    // SAFETY: CS_OPS_CDHASH writes the fixed 20-byte code-directory hash.
    let status = unsafe { csops(pid, CS_OPS_CDHASH, hash.as_mut_ptr().cast(), hash.len()) };
    (status == 0 && hash != [0; 20]).then_some(hash)
}
