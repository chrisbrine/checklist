use super::super::state::State;
use checklist_desktop_core::{
    DesktopError, DesktopHostHooks, DesktopResult, FilePickerOptions, NotificationRequest,
    PickedFile, UpdateAction, UpdateState, UpdateStatus,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

const FAILED: DesktopError = DesktopError::HostHook("native operation unavailable");

pub struct Hooks {
    state: Arc<State>,
    files: Mutex<HashMap<String, PathBuf>>,
    clipboard: Mutex<Option<arboard::Clipboard>>,
}

impl Hooks {
    pub fn new(state: Arc<State>) -> Self {
        Self {
            state,
            files: Mutex::default(),
            clipboard: Mutex::default(),
        }
    }

    fn paths(options: &FilePickerOptions) -> Vec<PathBuf> {
        let mut dialog = rfd::FileDialog::new().set_title(&options.title);
        if !options.allowed_extensions.is_empty() {
            dialog = dialog.add_filter("Files", &options.allowed_extensions);
        }
        if options.title == "Save As" {
            return dialog.save_file().into_iter().collect();
        }
        if options.multiple {
            return dialog.pick_files().unwrap_or_default();
        }
        dialog.pick_file().into_iter().collect()
    }
}

impl DesktopHostHooks for Hooks {
    fn pick_files(&self, options: &FilePickerOptions) -> DesktopResult<Vec<PickedFile>> {
        let paths = Self::paths(options);
        let mut files = self.files.lock().map_err(|_| FAILED)?;
        if paths.len() + files.len() > 256 {
            return Err(FAILED);
        }
        paths
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(FAILED)?
                    .to_owned();
                let size_bytes = path.metadata().map(|m| m.len()).unwrap_or_default();
                let handle = uuid::Uuid::new_v4().to_string();
                files.insert(handle.clone(), path);
                Ok(PickedFile {
                    handle,
                    name,
                    size_bytes,
                    media_type: "application/octet-stream".into(),
                })
            })
            .collect()
    }

    fn reveal_path(&self, handle: &str) -> DesktopResult<()> {
        let files = self.files.lock().map_err(|_| FAILED)?;
        let parent = files
            .get(handle)
            .and_then(|path| path.parent())
            .ok_or(FAILED)?;
        open::that_detached(parent).map_err(|_| FAILED)
    }

    fn write_clipboard(&self, text: &str) -> DesktopResult<()> {
        let mut clipboard = self.clipboard.lock().map_err(|_| FAILED)?;
        if clipboard.is_none() {
            *clipboard = Some(arboard::Clipboard::new().map_err(|_| FAILED)?)
        }
        clipboard
            .as_mut()
            .ok_or(FAILED)?
            .set_text(text.to_owned())
            .map_err(|_| FAILED)
    }

    fn notify(&self, notice: &NotificationRequest) -> DesktopResult<()> {
        notify_rust::Notification::new()
            .appname("Checklist")
            .summary(&notice.title)
            .body(&notice.body)
            .show()
            .map_err(|_| FAILED)?;
        Ok(())
    }

    fn update_status(&self) -> DesktopResult<UpdateStatus> {
        Ok(UpdateStatus {
            stream: self.state.config().update_stream(),
            current_version: env!("CARGO_PKG_VERSION").into(),
            available_version: None,
            state: UpdateState::Idle,
            message: None,
        })
    }

    fn handle_update(&self, action: UpdateAction) -> DesktopResult<UpdateStatus> {
        match action {
            UpdateAction::SwitchStream { stream } => {
                self.state
                    .update(|c| Ok(c.with_update_stream(stream)))
                    .map_err(|_| FAILED)?;
                self.update_status()
            }
            _ => Err(DesktopError::UnsupportedOperation(
                "no desktop update provider configured",
            )),
        }
    }
}

// AppKit must be installed on the event-loop thread. The smoke profile checks
// the WebKit handshake without registering a second global shortcut.
#[cfg(checklist_mac_bundle)]
mod appkit {
    use super::Hooks;
    use anyhow::{Result, ensure};
    use std::ffi::c_void;

    unsafe extern "C" {
        fn checklist_window(view: *const c_void, smoke: i32);
        fn checklist_window_ready() -> i32;
        fn checklist_open_files(data: *const u8, len: usize);
    }

    impl Hooks {
        pub fn attach_window(web: &wry::WebView, smoke: bool) {
            use wry::WebViewExtMacOS;
            let view = web.webview();
            // SAFETY: Wry owns the WKWebView on this main thread. Swift takes a weak reference.
            unsafe { checklist_window(std::ptr::from_ref(&*view).cast(), smoke.into()) };
        }

        pub fn verify_window() -> Result<()> {
            // SAFETY: invoked by the same main-thread event loop that attached the view.
            let ready = unsafe { checklist_window_ready() };
            ensure!(ready == 1, "Mac page did not reach the native bridge");
            Ok(())
        }

        pub fn open_files(files: Vec<std::path::PathBuf>) {
            if files.is_empty() {
                return;
            }
            if let Ok(bytes) = serde_json::to_vec(&files) {
                // SAFETY: the main-thread Swift handler copies the bytes before returning.
                unsafe { checklist_open_files(bytes.as_ptr(), bytes.len()) }
            }
        }
    }
}
