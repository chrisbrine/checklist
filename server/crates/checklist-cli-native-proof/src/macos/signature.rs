use std::{ffi::c_void, os::unix::ffi::OsStrExt, path::Path, ptr};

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
    fn CFEqual(first: Cf, second: Cf) -> u8;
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
    fn CFRelease(value: Cf);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecGuestAttributePid: Cf;
    static kSecCodeInfoUnique: Cf;
    fn SecCodeCopyGuestWithAttributes(host: Cf, attributes: Cf, flags: u32, code: *mut Cf) -> i32;
    fn SecCodeCheckValidity(code: Cf, flags: u32, requirement: Cf) -> i32;
    fn SecCodeCopyStaticCode(code: Cf, flags: u32, static_code: *mut Cf) -> i32;
    fn SecStaticCodeCreateWithPath(url: Cf, flags: u32, code: *mut Cf) -> i32;
    fn SecStaticCodeCheckValidity(code: Cf, flags: u32, requirement: Cf) -> i32;
    fn SecCodeCopySigningInformation(code: Cf, flags: u32, info: *mut Cf) -> i32;
    fn SecRequirementCreateWithString(text: Cf, flags: u32, requirement: *mut Cf) -> i32;
}

// These are owning wrappers for Create/Copy results. Borrowed constants and
// dictionary values remain owned by their frameworks or dictionaries.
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

pub fn verifies(pid: u32, path: &Path, claude: bool) -> bool {
    let signed = if claude { CLAUDE } else { CODEX };
    check(pid, path, signed).is_some()
}

const CLAUDE: &str = r#"anchor apple generic and identifier "com.anthropic.claude-code" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#;
const CODEX: &str = r#"anchor apple generic and identifier "codex" and certificate leaf[subject.OU] = "2DC432GLL2""#;
const GEMINI: &str =
    r#"anchor apple generic and identifier "cli" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#;

pub fn verifies_gemini(pid: u32, path: &Path) -> bool {
    check(pid, path, GEMINI).is_some()
}

fn check(pid: u32, path: &Path, requirement: &str) -> Option<()> {
    const NUMBER_I32: isize = 3;
    const UTF8: u32 = 0x0800_0100;
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 1)?;
    let path = path.as_os_str().as_bytes();
    let path_len = isize::try_from(path.len()).ok()?;
    // SAFETY: Inputs borrow valid buffers or CF objects for each call. Copy
    // and Create results are retained by Owned. Framework constants live for
    // the process. The guest attribute dictionary borrows its one key/value.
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
        let guest =
            Owned::result(|out| SecCodeCopyGuestWithAttributes(ptr::null(), attrs.0, 0, out))?;
        let text = Owned::new(CFStringCreateWithBytes(
            ptr::null(),
            requirement.as_ptr(),
            isize::try_from(requirement.len()).ok()?,
            UTF8,
            0,
        ))?;
        let requirement = Owned::result(|out| SecRequirementCreateWithString(text.0, 0, out))?;
        if SecCodeCheckValidity(guest.0, 0, requirement.0) != 0 {
            return None;
        }
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            path.as_ptr(),
            path_len,
            0,
        ))?;
        let file = Owned::result(|out| SecStaticCodeCreateWithPath(url.0, 0, out))?;
        if SecStaticCodeCheckValidity(file.0, 0, requirement.0) != 0 {
            return None;
        }
        let guest_static = Owned::result(|out| SecCodeCopyStaticCode(guest.0, 0, out))?;
        let guest_info =
            Owned::result(|out| SecCodeCopySigningInformation(guest_static.0, 0, out))?;
        let file_info = Owned::result(|out| SecCodeCopySigningInformation(file.0, 0, out))?;
        let guest_hash = CFDictionaryGetValue(guest_info.0, kSecCodeInfoUnique);
        let file_hash = CFDictionaryGetValue(file_info.0, kSecCodeInfoUnique);
        (!guest_hash.is_null() && !file_hash.is_null() && CFEqual(guest_hash, file_hash) != 0)
            .then_some(())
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
