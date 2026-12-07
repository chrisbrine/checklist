use std::{ffi::c_void, ptr};

type Cf = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFNumberCreate(allocator: Cf, kind: isize, value: *const c_void) -> Cf;
    fn CFDictionaryCreate(
        allocator: Cf,
        keys: *const Cf,
        values: *const Cf,
        count: isize,
        key_callbacks: Cf,
        value_callbacks: Cf,
    ) -> Cf;
    fn CFDictionaryGetValue(dict: Cf, key: Cf) -> Cf;
    fn CFStringCreateWithCString(allocator: Cf, text: *const libc::c_char, encoding: u32) -> Cf;
    fn CFDataGetLength(data: Cf) -> isize;
    fn CFDataGetBytePtr(data: Cf) -> *const u8;
    fn CFRelease(value: Cf);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecGuestAttributePid: Cf;
    static kSecCodeInfoUnique: Cf;
    fn SecCodeCopyGuestWithAttributes(host: Cf, attributes: Cf, flags: u32, code: *mut Cf) -> i32;
    fn SecCodeCheckValidity(code: Cf, flags: u32, requirement: Cf) -> i32;
    fn SecCodeCopyStaticCode(code: Cf, flags: u32, static_code: *mut Cf) -> i32;
    fn SecCodeCopySigningInformation(code: Cf, flags: u32, info: *mut Cf) -> i32;
    fn SecRequirementCreateWithString(text: Cf, flags: u32, requirement: *mut Cf) -> i32;
}

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: libc::c_uint, out: *mut c_void, size: libc::size_t) -> i32;
}

struct CfRef(Cf);

impl CfRef {
    fn create(value: Cf) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }

    fn copy(operation: impl FnOnce(*mut Cf) -> i32) -> Option<Self> {
        let mut value = ptr::null();
        let status = operation(&mut value);
        Self::create(value).filter(|_| status == 0)
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        // SAFETY: this is a retained result from a Create/Copy call.
        unsafe { CFRelease(self.0) };
    }
}

#[derive(Clone, Copy)]
pub(super) enum ClaudeImage {
    Worker,
    Helper,
    Desktop,
}

pub(super) fn claude_hash(pid: u32, image: ClaudeImage) -> Option<[u8; 20]> {
    let text = match image {
        ClaudeImage::Worker => c"anchor apple generic and identifier \"com.anthropic.claude-code\" and certificate leaf[subject.OU] = \"Q6L2SF6YDW\"",
        ClaudeImage::Helper => c"anchor apple generic and certificate leaf[subject.OU] = \"Q6L2SF6YDW\"",
        ClaudeImage::Desktop => c"anchor apple generic and identifier \"com.anthropic.claudefordesktop\" and certificate leaf[subject.OU] = \"Q6L2SF6YDW\"",
    };
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: CFNumber reads one i32. The static requirement is a C string.
    let (number, text) = unsafe {
        (
            CfRef::create(CFNumberCreate(ptr::null(), 3, (&raw const pid).cast()))?,
            CfRef::create(CFStringCreateWithCString(
                ptr::null(),
                text.as_ptr(),
                0x0800_0100,
            ))?,
        )
    };
    // SAFETY: each call uses live CF arguments and valid output slots.
    let code = unsafe {
        let attributes = CfRef::create(CFDictionaryCreate(
            ptr::null(),
            &raw const kSecGuestAttributePid,
            &number.0,
            1,
            ptr::null(),
            ptr::null(),
        ))?;
        let guest =
            CfRef::copy(|out| SecCodeCopyGuestWithAttributes(ptr::null(), attributes.0, 0, out))?;
        let requirement = CfRef::copy(|out| SecRequirementCreateWithString(text.0, 0, out))?;
        if SecCodeCheckValidity(guest.0, 0, requirement.0) != 0 {
            return None;
        }
        CfRef::copy(|out| SecCodeCopyStaticCode(guest.0, 0, out))?
    };
    code_hash(&code)
}

fn code_hash(code: &CfRef) -> Option<[u8; 20]> {
    // SAFETY: the signing dictionary owns its CFData value until this block ends.
    unsafe {
        let info = CfRef::copy(|out| SecCodeCopySigningInformation(code.0, 0, out))?;
        let hash = CFDictionaryGetValue(info.0, kSecCodeInfoUnique);
        if hash.is_null() || CFDataGetLength(hash) != 20 {
            return None;
        }
        let bytes = CFDataGetBytePtr(hash).cast::<[u8; 20]>();
        (!bytes.is_null()).then(|| bytes.read())
    }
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
