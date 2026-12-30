// Desktop lock state is also sampled before startup when no window exists.
#[cfg(checklist_mac_bundle)]
pub fn locked() -> bool {
    unsafe extern "C" {
        fn checklist_session_locked() -> i32;
    }
    // SAFETY: calls a synchronous CoreGraphics session query with no arguments.
    unsafe { checklist_session_locked() == 1 }
}

#[cfg(all(target_os = "macos", not(checklist_mac_bundle)))]
pub fn locked() -> bool {
    false
}

#[cfg(windows)]
pub fn locked() -> bool {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
        fn CloseDesktop(desktop: *mut c_void) -> i32;
    }
    // SAFETY: open for DESKTOP_READOBJECTS only and close the owned handle.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, 1);
        if desktop.is_null() {
            return true;
        }
        CloseDesktop(desktop);
        false
    }
}

#[cfg(target_os = "linux")]
pub fn locked() -> bool {
    use std::process::Command;
    std::env::var_os("XDG_SESSION_ID").is_some()
        && Command::new("/usr/bin/loginctl")
            .args(["show-session", "self", "--property=LockedHint", "--value"])
            .output()
            .is_ok_and(|output| output.status.success() && output.stdout == b"yes\n")
}

#[cfg(not(checklist_mac_bundle))]
pub fn monitor() {
    use crate::{settings::dispatch, window::Action};
    use std::time::{Duration, SystemTime};
    std::thread::spawn(|| {
        let mut paused = false;
        let mut last = SystemTime::now();
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let current = locked();
            if paused != current || last.elapsed().is_ok_and(|d| d > Duration::from_secs(7)) {
                dispatch(Action::Lifecycle(current));
            }
            paused = current;
            last = SystemTime::now();
        }
    });
}

#[cfg(checklist_mac_bundle)]
pub fn dismiss_preview() {
    unsafe extern "C" {
        fn checklist_dismiss_preview();
    }
    // SAFETY: the application event loop returns on its AppKit main thread.
    unsafe {
        checklist_dismiss_preview();
    }
}
