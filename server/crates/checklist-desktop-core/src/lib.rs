//! Platform-generic desktop core boundary for Checklist (`CL-1021`, `CL-1036`, `CL-1040`).
//!
//! Supplies origin-pinned configuration, owner P-256 signing & refresh-credential traits,
//! `PageSurface` / `AdminDesk` scope enforcement, OS capability & auto-updater hooks,
//! `checklist-client-transport` HTTP/SSE/transfer builders, and the protocol v1 bridge for
//! `apps/web/desktop-adapter.js` across macOS, Windows (WebView2), and Linux (`wry`).

mod api_path;
pub mod bridge;
mod bridge_hooks;
mod bridge_http;
pub mod bridge_protocol;
mod bridge_runtime;
mod bridge_types;
pub mod config;
pub mod error;
pub mod hooks;
pub mod key_store;
pub mod scope;
mod scope_types;
pub mod transport;
mod transport_requests;
mod transport_transfers;

pub use bridge::{BridgeDispatch, DesktopBridge, DesktopRuntime};
pub use bridge_protocol::{
    BridgeCapabilities, BridgeEvent, BridgeOperation, BridgeReply, BridgeRequest,
    MAX_REQUEST_NUMBER, PROTOCOL_VERSION, parse_view_cursor,
};
pub use config::{
    AppConfig, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MAX_WINDOW_EDGE, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH, UpdateStream, WindowGeometry, parse_pinned_origin,
};
pub use error::{DesktopError, DesktopResult};
pub use hooks::{
    DesktopHostHooks, FilePickerOptions, HeadlessHostHooks, NotificationRequest, PickedFile,
    UpdateAction, UpdateState, UpdateStatus,
};
pub use key_store::{MemoryOwnerKeyStore, OwnerKeyStore, RefreshCredentials};
pub use scope::{AdminArea, DesktopScope, MAX_SCOPE_PROJECTS, PageProject, SurfaceKind};
pub use transport::{
    DESKTOP_SSE_FRAME_LIMIT, DesktopTransport, OwnerCommandInput, OwnerHttpWriteInput,
    TransportReply,
};
