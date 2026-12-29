//! Consolidated CoreFoundation and Security.framework code-signature verification.

use std::{ffi::c_void, os::unix::ffi::OsStrExt, path::Path, ptr};

type Cf = *const c_void;

const NUMBER_I32: isize = 3;
const UTF8_ENCODING: u32 = 0x0800_0100;
const CS_VALID: i32 = 0x1;
const CS_RUNTIME: i32 = 0x10000;
const CS_DEBUGGED: i32 = 0x1000_0000;
// kSecCSCheckAllArchitectures | kSecCSStrictValidate
const STRICT_ALL_ARCH_FLAGS: u32 = 1 | 16;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFNumberCreate(allocator: Cf, kind: isize, value: *const c_void) -> Cf;
    fn CFNumberGetValue(number: Cf, kind: isize, value: *mut c_void) -> u8;
    fn CFDictionaryCreate(
        allocator: Cf,
        keys: *const Cf,
        values: *const Cf,
        count: isize,
        key_callbacks: Cf,
        value_callbacks: Cf,
    ) -> Cf;
    fn CFDictionaryGetValue(dict: Cf, key: Cf) -> Cf;
    fn CFEqual(first: Cf, second: Cf) -> u8;
    fn CFDataCreate(allocator: Cf, bytes: *const u8, length: isize) -> Cf;
    fn CFDataGetLength(data: Cf) -> isize;
    fn CFDataGetBytePtr(data: Cf) -> *const u8;
    fn CFStringCreateWithBytes(
        allocator: Cf,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> Cf;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: Cf,
        bytes: *const u8,
        length: isize,
        directory: u8,
    ) -> Cf;
    fn CFDateGetAbsoluteTime(date: Cf) -> f64;
    fn CFRelease(value: Cf);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecGuestAttributePid: Cf;
    static kSecGuestAttributeAudit: Cf;
    static kSecCodeInfoUnique: Cf;
    static kSecCodeInfoFlags: Cf;
    static kSecCodeInfoStatus: Cf;
    static kSecCodeInfoTime: Cf;
    fn SecCodeCopyGuestWithAttributes(host: Cf, attributes: Cf, flags: u32, code: *mut Cf) -> i32;
    fn SecCodeCheckValidity(code: Cf, flags: u32, requirement: Cf) -> i32;
    fn SecCodeCopyStaticCode(code: Cf, flags: u32, static_code: *mut Cf) -> i32;
    fn SecStaticCodeCreateWithPath(url: Cf, flags: u32, code: *mut Cf) -> i32;
    fn SecStaticCodeCheckValidity(code: Cf, flags: u32, requirement: Cf) -> i32;
    fn SecCodeCopySigningInformation(code: Cf, flags: u32, info: *mut Cf) -> i32;
    fn SecRequirementCreateWithString(text: Cf, flags: u32, requirement: *mut Cf) -> i32;
}

// Owning wrapper for Create/Copy results. Borrowed constants and dictionary
// values remain owned by their frameworks or dictionaries.
struct Owned(Cf);

impl Owned {
    fn new(ptr: Cf) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn result(call: impl FnOnce(*mut Cf) -> i32) -> Option<Self> {
        let mut value = ptr::null();
        let status = call(&mut value);
        Self::new(value).filter(|_| status == 0)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: CF objects from successful Copy/Create calls are retained.
        unsafe { CFRelease(self.0) };
    }
}

const CLAUDE: &str = r#"anchor apple generic and identifier "com.anthropic.claude-code" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#;
const CODEX: &str = r#"anchor apple generic and identifier "codex" and certificate leaf[subject.OU] = "2DC432GLL2""#;
const GEMINI: &str =
    r#"anchor apple generic and identifier "cli" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#;

pub fn verifies(pid: u32, path: &Path, claude: bool) -> bool {
    let signed = if claude { CLAUDE } else { CODEX };
    verify_pid_and_path(pid, path, signed)
}

pub fn verifies_gemini(pid: u32, path: &Path) -> bool {
    verify_pid_and_path(pid, path, GEMINI)
}

/// Validate a live process against `requirement` and return its 20-byte unique code hash.
pub fn verified_pid_hash(pid: u32, requirement: &str) -> Option<[u8; 20]> {
    let pid = i32::try_from(pid).ok()?;
    let guest = copy_guest_pid(pid)?;
    let req = compile_requirement(requirement)?;
    // SAFETY: `guest` and `req` are retained Security.framework objects.
    unsafe {
        if SecCodeCheckValidity(guest.0, 0, req.0) != 0 {
            return None;
        }
        let code = Owned::result(|out| SecCodeCopyStaticCode(guest.0, 0, out))?;
        let info = Owned::result(|out| SecCodeCopySigningInformation(code.0, 0, out))?;
        unique_hash(&info)
    }
}

/// Validate both a live process and its on-disk path against `requirement`, require identical
/// unique code hashes, and return the 20-byte hash.
pub fn verified_pid_and_path_hash(pid: i32, path: &Path, requirement: &str) -> Option<[u8; 20]> {
    let (guest_info, file_info) = validated_pair(pid, path, requirement)?;
    // SAFETY: both signing info dictionaries outlive the borrowed CFData lookups.
    unsafe {
        let a = CFDictionaryGetValue(guest_info.0, kSecCodeInfoUnique);
        let b = CFDictionaryGetValue(file_info.0, kSecCodeInfoUnique);
        if a.is_null() || b.is_null() || CFEqual(a, b) == 0 {
            return None;
        }
    }
    unique_hash(&guest_info)
}

/// Validate a live peer selected by kernel audit token against `requirement` with Hardened Runtime.
pub fn verify_hardened_audit_token(audit: &[u32; 8], requirement: &str) -> Option<()> {
    let req = compile_requirement(requirement)?;
    let guest = copy_guest_audit(audit)?;
    // SAFETY: `guest` and `req` are retained Security.framework objects.
    unsafe {
        if SecCodeCheckValidity(guest.0, 0, req.0) != 0 {
            return None;
        }
        let active = Owned::result(|out| SecCodeCopyStaticCode(guest.0, 0, out))?;
        let info = Owned::result(|out| SecCodeCopySigningInformation(active.0, 2, out))?;
        let dynamic = Owned::result(|out| SecCodeCopySigningInformation(guest.0, 8, out))?;
        let flags = info_i32(&info, kSecCodeInfoFlags)?;
        let status = info_i32(&dynamic, kSecCodeInfoStatus)?;
        (flags & CS_RUNTIME != 0 && status & (CS_VALID | CS_DEBUGGED) == CS_VALID).then_some(())
    }
}

/// Validate an on-disk binary strictly across all architectures with Hardened Runtime and return
/// its Apple absolute signing timestamp (seconds since 2001).
pub fn verified_hardened_path_time(path: &Path, requirement: &str) -> Option<f64> {
    let code = static_code_for_path(path)?;
    let req = compile_requirement(requirement)?;
    // SAFETY: `code` and `req` are retained Security.framework objects.
    unsafe {
        if SecStaticCodeCheckValidity(code.0, STRICT_ALL_ARCH_FLAGS, req.0) != 0 {
            return None;
        }
        let info = Owned::result(|out| SecCodeCopySigningInformation(code.0, 2, out))?;
        let time = CFDictionaryGetValue(info.0, kSecCodeInfoTime);
        let hardened = info_i32(&info, kSecCodeInfoFlags)? & CS_RUNTIME != 0;
        (hardened && !time.is_null()).then(|| CFDateGetAbsoluteTime(time))
    }
}

fn verify_pid_and_path(pid: u32, path: &Path, requirement: &str) -> bool {
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 1) else {
        return false;
    };
    let Some((guest_info, file_info)) = validated_pair(pid, path, requirement) else {
        return false;
    };
    // SAFETY: both signing dictionaries outlive the borrowed CFData equality check.
    unsafe {
        let guest_hash = CFDictionaryGetValue(guest_info.0, kSecCodeInfoUnique);
        let file_hash = CFDictionaryGetValue(file_info.0, kSecCodeInfoUnique);
        !guest_hash.is_null() && !file_hash.is_null() && CFEqual(guest_hash, file_hash) != 0
    }
}

fn validated_pair(pid: i32, path: &Path, requirement: &str) -> Option<(Owned, Owned)> {
    let guest = copy_guest_pid(pid)?;
    let file = static_code_for_path(path)?;
    let req = compile_requirement(requirement)?;
    // SAFETY: all objects are retained for the duration of these Security calls.
    unsafe {
        if SecCodeCheckValidity(guest.0, 0, req.0) != 0
            || SecStaticCodeCheckValidity(file.0, 0, req.0) != 0
        {
            return None;
        }
        let guest_static = Owned::result(|out| SecCodeCopyStaticCode(guest.0, 0, out))?;
        let guest_info =
            Owned::result(|out| SecCodeCopySigningInformation(guest_static.0, 0, out))?;
        let file_info = Owned::result(|out| SecCodeCopySigningInformation(file.0, 0, out))?;
        Some((guest_info, file_info))
    }
}

fn compile_requirement(requirement: &str) -> Option<Owned> {
    let len = isize::try_from(requirement.len()).ok()?;
    // SAFETY: `requirement` bytes are valid UTF-8 for the call; `text` is retained.
    unsafe {
        let text = Owned::new(CFStringCreateWithBytes(
            ptr::null(),
            requirement.as_ptr(),
            len,
            UTF8_ENCODING,
            0,
        ))?;
        Owned::result(|out| SecRequirementCreateWithString(text.0, 0, out))
    }
}

fn static_code_for_path(path: &Path) -> Option<Owned> {
    let bytes = path.as_os_str().as_bytes();
    let len = isize::try_from(bytes.len()).ok()?;
    // SAFETY: `bytes` outlives `CFURLCreateFromFileSystemRepresentation`.
    unsafe {
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            len,
            0,
        ))?;
        Owned::result(|out| SecStaticCodeCreateWithPath(url.0, 0, out))
    }
}

fn copy_guest_pid(pid: i32) -> Option<Owned> {
    // SAFETY: `pid` and `pid_number` outlive the dictionary and guest copy call.
    unsafe {
        let pid_number = Owned::new(CFNumberCreate(
            ptr::null(),
            NUMBER_I32,
            (&raw const pid).cast(),
        ))?;
        let attrs = Owned::new(CFDictionaryCreate(
            ptr::null(),
            &raw const kSecGuestAttributePid,
            &pid_number.0,
            1,
            ptr::null(),
            ptr::null(),
        ))?;
        Owned::result(|out| SecCodeCopyGuestWithAttributes(ptr::null(), attrs.0, 0, out))
    }
}

fn copy_guest_audit(audit: &[u32; 8]) -> Option<Owned> {
    // SAFETY: CFData copies the audit token; dictionary borrows key/value for the call.
    unsafe {
        let token = Owned::new(CFDataCreate(
            ptr::null(),
            audit.as_ptr().cast(),
            size_of_val(audit) as isize,
        ))?;
        let attrs = Owned::new(CFDictionaryCreate(
            ptr::null(),
            &raw const kSecGuestAttributeAudit,
            &token.0,
            1,
            ptr::null(),
            ptr::null(),
        ))?;
        Owned::result(|out| SecCodeCopyGuestWithAttributes(ptr::null(), attrs.0, 0, out))
    }
}

fn unique_hash(info: &Owned) -> Option<[u8; 20]> {
    // SAFETY: `info` owns the signing dictionary and its borrowed CFData value.
    unsafe {
        let hash = CFDictionaryGetValue(info.0, kSecCodeInfoUnique);
        if hash.is_null() || CFDataGetLength(hash) != 20 {
            return None;
        }
        let bytes = CFDataGetBytePtr(hash).cast::<[u8; 20]>();
        (!bytes.is_null()).then(|| bytes.read())
    }
}

fn info_i32(info: &Owned, key: Cf) -> Option<i32> {
    let mut result = 0_i32;
    // SAFETY: caller supplies a CFNumber key; CFNumberGetValue writes one i32.
    unsafe {
        let value = CFDictionaryGetValue(info.0, key);
        (!value.is_null() && CFNumberGetValue(value, NUMBER_I32, (&raw mut result).cast()) != 0)
            .then_some(result)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn macos_process_signature_rejects_invalid_selector() {
        let verify =
            std::hint::black_box(super::verifies as fn(u32, &std::path::Path, bool) -> bool);
        assert!(!verify(0, std::path::Path::new("/fixture/unopened"), false));
    }
}
