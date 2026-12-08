use std::{
    ffi::{CStr, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::null,
};

type Cf = *const c_void;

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
    fn CFDataGetLength(value: Cf) -> isize;
    fn CFDataGetBytePtr(value: Cf) -> *const u8;
    fn CFDataCreate(allocator: Cf, bytes: *const u8, length: isize) -> Cf;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: Cf,
        bytes: *const u8,
        length: isize,
        directory: u8,
    ) -> Cf;
    fn CFStringCreateWithCString(allocator: Cf, value: *const libc::c_char, encoding: u32) -> Cf;
    fn CFRelease(value: Cf);
    fn CFDateGetAbsoluteTime(date: Cf) -> f64;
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

struct Object(Cf);

impl Object {
    fn create(value: Cf) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }

    fn copy(call: impl FnOnce(*mut Cf) -> i32) -> Option<Self> {
        let mut output = null();
        let status = call(&mut output);
        Self::create(output).filter(|_| status == 0)
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: Object owns one Create or Copy reference.
        unsafe { CFRelease(self.0) };
    }
}

pub(super) fn hash(pid: i32, path: &Path) -> Option<[u8; 20]> {
    let policy = c"anchor apple generic and identifier \"org.checklist.app.cli\" and certificate leaf[subject.OU] = \"M97PTQ2G59\"";
    let bytes = path.as_os_str().as_bytes();
    let size = isize::try_from(bytes.len()).ok()?;
    // SAFETY: Buffers and the dictionary's borrowed key and value outlive their use.
    // Objects created or copied by either framework have a retained reference.
    unsafe {
        let number = Object::create(CFNumberCreate(null(), 3, (&raw const pid).cast()))?;
        let attrs = Object::create(CFDictionaryCreate(
            null(),
            &raw const kSecGuestAttributePid,
            &number.0,
            1,
            null(),
            null(),
        ))?;
        let active = Object::copy(|out| SecCodeCopyGuestWithAttributes(null(), attrs.0, 0, out))?;
        let url = Object::create(CFURLCreateFromFileSystemRepresentation(
            null(),
            bytes.as_ptr(),
            size,
            0,
        ))?;
        let installed = Object::copy(|out| SecStaticCodeCreateWithPath(url.0, 0, out))?;
        let text = Object::create(CFStringCreateWithCString(
            null(),
            policy.as_ptr(),
            0x0800_0100,
        ))?;
        let requirement = Object::copy(|out| SecRequirementCreateWithString(text.0, 0, out))?;
        if SecCodeCheckValidity(active.0, 0, requirement.0) != 0
            || SecStaticCodeCheckValidity(installed.0, 0, requirement.0) != 0
        {
            return None;
        }
        let running = Object::copy(|out| SecCodeCopyStaticCode(active.0, 0, out))?;
        let running = Object::copy(|out| SecCodeCopySigningInformation(running.0, 0, out))?;
        let installed = Object::copy(|out| SecCodeCopySigningInformation(installed.0, 0, out))?;
        let a = CFDictionaryGetValue(running.0, kSecCodeInfoUnique);
        let b = CFDictionaryGetValue(installed.0, kSecCodeInfoUnique);
        if a.is_null() || b.is_null() || CFEqual(a, b) == 0 || CFDataGetLength(a) != 20 {
            return None;
        }
        std::slice::from_raw_parts(CFDataGetBytePtr(a), 20)
            .try_into()
            .ok()
    }
}

/// The Developer ID clauses shared by the app and its nested CLI: the Apple anchor,
/// the Developer ID certificate fields, the team, and no debug or injection entitlements.
macro_rules! developer_id {
    () => {
        " and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"M97PTQ2G59\" and !(entitlement[\"com.apple.security.get-task-allow\"] exists) and !(entitlement[\"com.apple.security.cs.disable-library-validation\"] exists) and !(entitlement[\"com.apple.security.cs.allow-dyld-environment-variables\"] exists) and !(entitlement[\"com.apple.security.cs.disable-executable-page-protection\"] exists) and !(entitlement[\"com.apple.security.cs.allow-unsigned-executable-memory\"] exists)"
    };
}

fn requirement(text: &'static str) -> Option<&'static CStr> {
    CStr::from_bytes_with_nul(text.as_bytes()).ok()
}

pub(super) fn app_signer(audit: &[u32; 8]) -> Option<()> {
    let policy = requirement(concat!(
        "identifier \"org.checklist.app\"",
        developer_id!(),
        "\0"
    ))?;
    // SAFETY: CFData copies the complete kernel token. The dictionary borrows
    // its key and value until SecCode resolves that exact guest.
    unsafe {
        let token = Object::create(CFDataCreate(
            null(),
            audit.as_ptr().cast(),
            size_of_val(audit) as isize,
        ))?;
        let attrs = Object::create(CFDictionaryCreate(
            null(),
            &raw const kSecGuestAttributeAudit,
            &token.0,
            1,
            null(),
            null(),
        ))?;
        let guest = Object::copy(|out| SecCodeCopyGuestWithAttributes(null(), attrs.0, 0, out))?;
        let policy = Object::create(CFStringCreateWithCString(
            null(),
            policy.as_ptr(),
            0x0800_0100,
        ))?;
        let requirement = Object::copy(|out| SecRequirementCreateWithString(policy.0, 0, out))?;
        if SecCodeCheckValidity(guest.0, 0, requirement.0) != 0 {
            return None;
        }
        hardened_app(&guest)
    }
}

const CS_RUNTIME: i32 = 0x10000;

/// Validate a protected on-disk copy of the nested CLI against the Developer ID
/// requirement on every architecture, with Hardened Runtime. Return its signed
/// time (seconds since 2001), which only the signer can set.
pub(super) fn signed_cli(path: &Path) -> Option<f64> {
    // kSecCSCheckAllArchitectures | kSecCSStrictValidate
    const FLAGS: u32 = 1 | 16;
    let policy = requirement(concat!(
        "identifier \"org.checklist.app.cli\"",
        developer_id!(),
        "\0"
    ))?;
    let bytes = path.as_os_str().as_bytes();
    let size = isize::try_from(bytes.len()).ok()?;
    // SAFETY: Buffers outlive their use. Each created or copied object holds a
    // retained reference; the signing time is borrowed from the live dictionary.
    unsafe {
        let url = Object::create(CFURLCreateFromFileSystemRepresentation(
            null(),
            bytes.as_ptr(),
            size,
            0,
        ))?;
        let code = Object::copy(|out| SecStaticCodeCreateWithPath(url.0, 0, out))?;
        let text = Object::create(CFStringCreateWithCString(
            null(),
            policy.as_ptr(),
            0x0800_0100,
        ))?;
        let requirement = Object::copy(|out| SecRequirementCreateWithString(text.0, 0, out))?;
        if SecStaticCodeCheckValidity(code.0, FLAGS, requirement.0) != 0 {
            return None;
        }
        let info = Object::copy(|out| SecCodeCopySigningInformation(code.0, 2, out))?;
        let time = CFDictionaryGetValue(info.0, kSecCodeInfoTime);
        let hardened = number(&info, kSecCodeInfoFlags)? & CS_RUNTIME != 0;
        (hardened && !time.is_null()).then(|| CFDateGetAbsoluteTime(time))
    }
}

fn hardened_app(guest: &Object) -> Option<()> {
    const CS_VALID: i32 = 0x1;
    const CS_DEBUGGED: i32 = 0x10000000;
    // SAFETY: The Security calls receive retained code objects and return
    // retained dictionaries. The framework keys match those dictionaries.
    unsafe {
        let active = Object::copy(|out| SecCodeCopyStaticCode(guest.0, 0, out))?;
        let info = Object::copy(|out| SecCodeCopySigningInformation(active.0, 2, out))?;
        let dynamic = Object::copy(|out| SecCodeCopySigningInformation(guest.0, 8, out))?;
        let flags = number(&info, kSecCodeInfoFlags)?;
        let status = number(&dynamic, kSecCodeInfoStatus)?;
        (flags & CS_RUNTIME != 0 && status & (CS_VALID | CS_DEBUGGED) == CS_VALID).then_some(())
    }
}

fn number(info: &Object, key: Cf) -> Option<i32> {
    let mut result = 0_i32;
    // SAFETY: The caller uses a CFNumber key. CFNumberGetValue writes the
    // requested signed 32-bit representation to the live output.
    unsafe {
        let value = CFDictionaryGetValue(info.0, key);
        (!value.is_null() && CFNumberGetValue(value, 3, (&raw mut result).cast()) != 0)
            .then_some(result)
    }
}
