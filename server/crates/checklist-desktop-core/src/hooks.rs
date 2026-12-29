//! Platform-generic OS capability hooks for desktop shells (`CL-1036`) and in-app updates (`CL-1040`).

use crate::config::UpdateStream;
use crate::error::{DesktopError, DesktopResult};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// Native file-picker request shaped by the page without exposing arbitrary filesystem paths.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePickerOptions {
    pub title: String,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub allowed_extensions: Vec<String>,
}

/// Sanitized metadata for one user-picked file; local filesystem paths remain host-private.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickedFile {
    pub handle: String,
    pub name: String,
    pub size_bytes: u64,
    pub media_type: String,
}

/// Desktop OS notification request routed to the host notification center.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationRequest {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// Lifecycle state for the in-app auto-updater (`CL-1040`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Checking,
    Available,
    Downloading,
    ReadyToRestart,
    UpToDate,
    Error,
}

/// Current release-channel and update status returned to the desktop UI.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateStatus {
    pub stream: UpdateStream,
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    pub state: UpdateState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Explicit owner-initiated auto-updater actions (`CL-1040`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum UpdateAction {
    Check,
    Apply,
    SwitchStream { stream: UpdateStream },
}

/// Narrow OS capability interface implemented by macOS, Windows, and Linux desktop shells.
pub trait DesktopHostHooks: Send + Sync {
    /// Open a native file picker and return host-managed handles + display metadata.
    fn pick_files(&self, options: &FilePickerOptions) -> DesktopResult<Vec<PickedFile>>;

    /// Reveal or open an already host-authorized local file handle in the OS shell.
    fn reveal_path(&self, handle: &str) -> DesktopResult<()>;

    /// Copy plain UTF-8 text to the OS clipboard.
    fn write_clipboard(&self, text: &str) -> DesktopResult<()>;

    /// Show an OS desktop notification with optional Checklist navigation target.
    fn notify(&self, notice: &NotificationRequest) -> DesktopResult<()>;

    /// Query the current auto-updater stream and installation state (`CL-1040`).
    fn update_status(&self) -> DesktopResult<UpdateStatus>;

    /// Run an explicit check, apply, or channel switch (`testing` / `nightly`) on the updater.
    fn handle_update(&self, action: UpdateAction) -> DesktopResult<UpdateStatus>;
}

/// Safe non-interactive hook implementation for headless hosts and deterministic tests.
pub struct HeadlessHostHooks {
    status: Mutex<UpdateStatus>,
}

impl HeadlessHostHooks {
    pub fn new(stream: UpdateStream, current_version: &str) -> Self {
        Self {
            status: Mutex::new(UpdateStatus {
                stream,
                current_version: current_version.to_owned(),
                available_version: None,
                state: UpdateState::Idle,
                message: None,
            }),
        }
    }
}

impl DesktopHostHooks for HeadlessHostHooks {
    fn pick_files(&self, _options: &FilePickerOptions) -> DesktopResult<Vec<PickedFile>> {
        Err(DesktopError::UnsupportedOperation(
            "file picker unavailable in headless host",
        ))
    }

    fn reveal_path(&self, _handle: &str) -> DesktopResult<()> {
        Err(DesktopError::UnsupportedOperation(
            "path reveal unavailable in headless host",
        ))
    }

    fn write_clipboard(&self, _text: &str) -> DesktopResult<()> {
        Err(DesktopError::UnsupportedOperation(
            "clipboard unavailable in headless host",
        ))
    }

    fn notify(&self, _notice: &NotificationRequest) -> DesktopResult<()> {
        Err(DesktopError::UnsupportedOperation(
            "notifications unavailable in headless host",
        ))
    }

    fn update_status(&self) -> DesktopResult<UpdateStatus> {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| DesktopError::HostHook("update status lock poisoned"))
    }

    fn handle_update(&self, action: UpdateAction) -> DesktopResult<UpdateStatus> {
        let mut guard = self
            .status
            .lock()
            .map_err(|_| DesktopError::HostHook("update status lock poisoned"))?;
        match action {
            UpdateAction::Check => guard.state = UpdateState::UpToDate,
            UpdateAction::Apply => {
                return Err(DesktopError::UnsupportedOperation(
                    "no update package staged for headless apply",
                ));
            }
            UpdateAction::SwitchStream { stream } => {
                guard.stream = stream;
                guard.available_version = None;
                guard.state = UpdateState::Idle;
            }
        }
        Ok(guard.clone())
    }
}
