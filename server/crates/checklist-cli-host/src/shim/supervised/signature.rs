use std::{ffi::c_void, os::unix::ffi::OsStrExt, path::Path, ptr::null};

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
    fn CFDataGetLength(value: Cf) -> isize;
    fn CFDataGetBytePtr(value: Cf) -> *const u8;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: Cf,
        bytes: *const u8,
        length: isize,
        directory: u8,
    ) -> Cf;
    fn CFStringCreateWithCString(allocator: Cf, value: *const libc::c_char, encoding: u32) -> Cf;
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
            c"anchor apple generic".as_ptr(),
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
