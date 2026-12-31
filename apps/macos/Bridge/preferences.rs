use super::{Action, Settings, dispatch};
use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicI32, Ordering};

static PERMISSION: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" {
    fn checklist_preferences(
        data: *const u8,
        len: usize,
        handler: extern "C" fn(i32, *const u8, usize),
    ) -> i32;
    fn checklist_alert(data: *const u8, len: usize);
}

extern "C" fn action(code: i32, data: *const u8, len: usize) {
    let action = match code {
        1 => Action::New,
        2 => Action::Reopen,
        3 => Action::Capture,
        4 => Action::Show,
        5 => Action::Quit,
        8 => Action::Clipboard,
        20 | 21 => Action::Lifecycle(code == 20),
        22 | 23 => Action::Occlusion(code == 22),
        24 => Action::Activated,
        6 | 7 => return alert_action(code, data, len),
        10..=15 => return PERMISSION.store(code - 10, Ordering::Release),
        _ => return,
    };
    dispatch(action);
}

fn alert_action(code: i32, data: *const u8, len: usize) {
    if data.is_null() || len > 4096 {
        return;
    }
    // SAFETY: Swift holds the immutable JSON buffer for this synchronous callback.
    let raw = unsafe { std::slice::from_raw_parts(data, len) };
    if let Ok([project, ticket]) = serde_json::from_slice::<[String; 2]>(raw) {
        dispatch(Action::Alert(project, ticket, code == 7))
    }
}

pub fn permission() -> &'static str {
    match PERMISSION.load(Ordering::Acquire) {
        0 => "Notifications not requested",
        1 => "Notifications denied",
        2..=4 => "Notifications allowed",
        _ => "Checking permission…",
    }
}
pub fn active() -> bool {
    true
}
pub fn apply(settings: &Settings) -> Result<()> {
    let bytes = serde_json::to_vec(settings)?;
    // SAFETY: main thread only. Swift copies settings and retains only the static callback.
    ensure!(
        unsafe { checklist_preferences(bytes.as_ptr(), bytes.len(), action) } == 1,
        "shortcut unavailable"
    );
    Ok(())
}
pub fn alert(
    alert: &notify_rust::Notification,
    notice: &checklist_desktop_core::NotificationRequest,
    request: bool,
) -> Result<()> {
    let bytes = serde_json::to_vec(&serde_json::json!({"title":alert.summary,"body":alert.body,
        "kind": if request { "request" } else { "ticket" },"project_id":notice.project_id.as_deref().unwrap_or_default(),"task_id":notice.task_id.as_deref().unwrap_or_default()}))?;
    // SAFETY: Swift copies the notification fields synchronously.
    unsafe { checklist_alert(bytes.as_ptr(), bytes.len()) };
    Ok(())
}

// The Rust harness uses worker threads. AppKit requires a main thread, so
// link a tiny test main to the exact Swift object already built by Cargo.
#[test]
fn native_preview_panel_close_and_bundle_identity() {
    use std::{fs, path::Path, process::Command};
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let main = dir.join("main.c");
    let exe = dir.join("panel-test");
    fs::write(&main, "extern int checklist_preview_fixture(void);\nint main(void) { return checklist_preview_fixture() != 1; }\n").unwrap();
    let sdk = Command::new("xcrun")
        .arg("--show-sdk-path")
        .output()
        .unwrap();
    assert!(sdk.status.success());
    let lib = format!(
        "-L{}/usr/lib/swift",
        std::str::from_utf8(&sdk.stdout).unwrap().trim()
    );
    let object = Path::new(env!("OUT_DIR")).join("ChecklistBridge.o");
    let status = Command::new("xcrun")
        .args(["clang", "-mmacosx-version-min=14.0"])
        .arg(lib)
        .arg("-Wl,-rpath,/usr/lib/swift")
        .arg(main)
        .arg(object)
        .arg("-o")
        .arg(&exe)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(Command::new(exe).status().unwrap().success());
}
