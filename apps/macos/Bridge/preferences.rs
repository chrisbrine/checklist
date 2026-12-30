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
        6 | 7 if !data.is_null() && len <= 4096 => {
            // SAFETY: Swift holds the immutable JSON buffer for this synchronous callback.
            let raw = unsafe { std::slice::from_raw_parts(data, len) };
            let Ok([project, ticket]) = serde_json::from_slice::<[String; 2]>(raw) else {
                return;
            };
            Action::Alert(project, ticket, code == 7)
        }
        10..=15 => return PERMISSION.store(code - 10, Ordering::Release),
        _ => return,
    };
    dispatch(action);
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
