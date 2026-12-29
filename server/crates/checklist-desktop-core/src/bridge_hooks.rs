//! Host capability hook dispatch helpers for `DesktopBridge`.

use crate::bridge::{BridgeDispatch, DesktopBridge};
use crate::bridge_protocol::{BridgeOperation, BridgeReply, BridgeRequest};
use crate::config::WindowGeometry;
use crate::error::{DesktopError, DesktopResult};
use crate::hooks::{FilePickerOptions, NotificationRequest, UpdateAction};
use serde_json::{Map, Value, json};

pub(crate) fn handle_host_hook(
    bridge: &mut DesktopBridge,
    req: BridgeRequest,
) -> DesktopResult<BridgeDispatch> {
    let mut data = Map::new();
    match req.operation {
        BridgeOperation::HostPickFiles
        | BridgeOperation::HostReveal
        | BridgeOperation::HostClipboard
        | BridgeOperation::HostNotify => dispatch_io_hook(bridge, &req, &mut data)?,
        BridgeOperation::HostUpdateStatus
        | BridgeOperation::HostUpdateAction
        | BridgeOperation::HostWindowGeometry => dispatch_state_hook(bridge, &req, &mut data)?,
        _ => return Err(DesktopError::InvalidProtocol("not a host hook operation")),
    }
    Ok(BridgeDispatch::Reply(BridgeReply::success(
        bridge.view,
        req.number,
        data,
    )))
}

fn dispatch_io_hook(
    bridge: &DesktopBridge,
    req: &BridgeRequest,
    data: &mut Map<String, Value>,
) -> DesktopResult<()> {
    match req.operation {
        BridgeOperation::HostPickFiles => dispatch_pick_files(bridge, req.field("options"), data),
        BridgeOperation::HostReveal => bridge.hooks.reveal_path(req.field("handle")),
        BridgeOperation::HostClipboard => bridge.hooks.write_clipboard(req.field("text")),
        BridgeOperation::HostNotify => dispatch_notify(bridge, req.field("notice")),
        _ => Err(DesktopError::InvalidProtocol("not an I/O host hook")),
    }
}

fn dispatch_state_hook(
    bridge: &mut DesktopBridge,
    req: &BridgeRequest,
    data: &mut Map<String, Value>,
) -> DesktopResult<()> {
    match req.operation {
        BridgeOperation::HostUpdateStatus => {
            data.insert("update".to_owned(), json!(bridge.hooks.update_status()?));
            Ok(())
        }
        BridgeOperation::HostUpdateAction => {
            dispatch_update_action(bridge, req.field("action"), data)
        }
        BridgeOperation::HostWindowGeometry => {
            dispatch_window(bridge, req.field("geometry"), data)
        }
        _ => Err(DesktopError::InvalidProtocol("not a state host hook")),
    }
}

fn dispatch_pick_files(
    bridge: &DesktopBridge,
    raw: &str,
    data: &mut Map<String, Value>,
) -> DesktopResult<()> {
    let options: FilePickerOptions = serde_json::from_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid file picker options"))?;
    let valid_exts = options.allowed_extensions.len() <= 64
        && options.allowed_extensions.iter().all(|ext| {
            !ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if !valid_exts {
        return Err(DesktopError::InvalidProtocol(
            "invalid file picker extension filter",
        ));
    }
    data.insert("files".to_owned(), json!(bridge.hooks.pick_files(&options)?));
    Ok(())
}

fn dispatch_notify(bridge: &DesktopBridge, raw: &str) -> DesktopResult<()> {
    let notice: NotificationRequest = serde_json::from_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid notification payload"))?;
    if !bridge.scope.allows_project(notice.project_id.as_deref()) {
        return Err(DesktopError::ScopeDenied("notification project out of scope"));
    }
    bridge.hooks.notify(&notice)
}

fn dispatch_update_action(
    bridge: &mut DesktopBridge,
    raw: &str,
    data: &mut Map<String, Value>,
) -> DesktopResult<()> {
    let action: UpdateAction = serde_json::from_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid update action payload"))?;
    let status = bridge.hooks.handle_update(action)?;
    if let UpdateAction::SwitchStream { stream } = action {
        bridge.transport.set_update_stream(stream);
    }
    data.insert("update".to_owned(), json!(status));
    Ok(())
}

fn dispatch_window(
    bridge: &mut DesktopBridge,
    raw: &str,
    data: &mut Map<String, Value>,
) -> DesktopResult<()> {
    let geometry: WindowGeometry = serde_json::from_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid window geometry payload"))?;
    bridge.transport.set_window(geometry)?;
    data.insert("window".to_owned(), json!(bridge.transport.config().window()));
    Ok(())
}
