mod local;
use crate::{assets::DOCUMENT, capabilities, events, state::State};
use anyhow::Result;
use checklist_client_transport::sse::Frame;
use checklist_desktop_core::{
    BridgeCapabilities, BridgeDispatch, BridgeOperation, BridgeReply, BridgeRequest, DesktopBridge,
    DesktopError, DesktopRuntime, PageProject,
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

use uuid::Uuid;
use wry::{RequestAsyncResponder, WebView, http::Request};

pub enum Signal {
    Message(String),
    Entry(RequestAsyncResponder, Request<Vec<u8>>),
    Reply(BridgeReply),
    Frame(Frame),
    Scope(Vec<PageProject>),
    MediaBroadcast(crate::media::MediaNotice),
    DwellTick,
    Timeout,
}

pub fn capabilities() -> BridgeCapabilities {
    let requests = [
        "host_pick_files",
        "host_reveal",
        "host_clipboard",
        "host_notify",
        "host_update_status",
        "host_update_action",
        "host_window_geometry",
    ]
    .map(String::from)
    .to_vec();
    BridgeCapabilities {
        chrome: "app".into(),
        actions: vec!["*".into()],
        capabilities: [
            requests.clone(),
            vec![
                "workspaces".into(),
                "desktop_settings".into(),
                "verify_workspace".into(),
            ],
        ]
        .concat(),
        requests,
        start: BTreeMap::new(),
        place: String::new(),
        modifier: modifier().into(),
    }
}

pub(super) fn host_capabilities() -> BridgeCapabilities {
    let mut caps = capabilities();
    use crate::platform::peer::Channel;
    capabilities::advertise(
        &mut caps,
        Channel::Files.available(),
        capabilities::pairing_available(),
        crate::platform::owner::available(),
    );
    crate::media::advertise(&mut caps, crate::platform::owner::picker_available(), true);
    caps
}

fn modifier() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    }
}

pub fn bootstrap(view: Uuid, smoke: Option<&crate::window::Probe>) -> String {
    let probe = match smoke {
        None => "",
        #[cfg(checklist_mac_bundle)]
        Some(p) if p.verified.is_none() => concat!(
            include_str!("service-probe.js"),
            include_str!("../../macos/Bridge/workspace-probe.js"),
            "\nawait place(\"smoke-receipt\");"
        ),
        #[cfg(not(checklist_mac_bundle))]
        Some(p) if p.verified.is_none() => concat!(
            include_str!("service-probe.js"),
            "\nawait place(\"smoke-receipt\");"
        ),
        Some(_) => include_str!("probe.js"),
    };
    include_str!("bootstrap.js")
        .replace("__DOCUMENT__", DOCUMENT)
        .replace("__VIEW__", &view.to_string())
        .replace("__MODIFIER__", modifier())
        .replace("__PROBE__", probe)
        .replace("__COMMAND__", &Uuid::new_v4().to_string())
        .replace("__DRAFTS__", include_str!("drafts.js"))
}

pub fn document(url: &str) -> bool {
    url.split('#').next() == Some(DOCUMENT)
}

fn validated(raw: &str, view: Uuid) -> Option<BridgeRequest> {
    if raw.len() > 96 * 1024 * 1024 {
        return None;
    }
    checklist_wire::json_input::decode_unique::<serde::de::IgnoredAny>(raw.as_bytes()).ok()?;
    BridgeRequest::parse(raw, view, 0).ok()
}

#[derive(Default)]
pub struct Navigation(std::sync::Mutex<Option<String>>);

impl Navigation {
    pub fn allow(&self, url: &str) -> bool {
        if !document(url) {
            return false;
        }
        let mut current = self.0.lock().expect("navigation state");
        if current.as_deref() == Some(url) {
            return false;
        }
        *current = Some(url.to_owned());
        true
    }
}

pub struct Page {
    pub clipboard: Option<capabilities::Clipboard>,
    pub updater: crate::updater::Updater,
    pub capabilities: BridgeCapabilities,
    pub bridge: DesktopBridge,
    pub state: Arc<State>,
    pub worker: crate::runtime::Queue,
    pub subscription: tokio::sync::watch::Sender<bool>,
    pub draft_buffer: crate::drafts::Buffer,
    pub windows: crate::window::Actions,
    pub media: crate::media::MediaHub,
    pub proxy: crate::window::Proxy,
    pub ready: bool,
    pub rendered: bool,
    pub confirmed: bool,
}

impl Page {
    pub fn process(&mut self, web: &WebView, signal: Signal) -> Result<()> {
        match signal {
            Signal::Message(raw) => self.request(web, &raw)?,
            Signal::Reply(reply) => deliver(web, "reply", &reply)?,
            Signal::Frame(frame) => {
                if let Some(event) = events::project(&mut self.bridge, frame) {
                    deliver(web, "event", &event)?
                }
            }
            Signal::Scope(projects) => {
                if let Some(event) = self.bridge.replace_projects(projects)? {
                    deliver(web, "event", &event)?
                }
            }
            Signal::Entry(..) | Signal::Timeout | Signal::MediaBroadcast(_) | Signal::DwellTick => {
                anyhow::bail!("unexpected window event")
            }
        }
        Ok(())
    }

    fn request(&mut self, web: &WebView, raw: &str) -> Result<()> {
        let view = self.bridge.view();
        let envelope = capabilities::envelope(raw).unwrap_or(std::borrow::Cow::Borrowed(raw));
        let direct = matches!(envelope, std::borrow::Cow::Owned(_));
        let raw = envelope.as_ref();
        let Some(req) = validated(raw, view) else {
            if let Some(reply) = self.bridge.reject_invalid(raw) {
                deliver(web, "reply", &reply)?;
            }
            return Ok(());
        };
        let reply = match self.bridge.prepare_request(raw) {
            Ok(BridgeDispatch::Reply(mut reply)) => {
                if let Some(project) = self.folder_request(&req, reply.ok) {
                    return self.verify_folder(web, project, reply, req.number);
                }
                if reply.ok {
                    match self.local_request(&req, direct, &mut reply) {
                        Ok(true) => return Ok(()),
                        Ok(false) => {}
                        Err(_) => {
                            reply = BridgeReply::failure(
                                view,
                                req.number,
                                &DesktopError::HostHook("Could not verify the desktop request."),
                            )
                        }
                    }
                }
                reply
            }
            Ok(dispatch) => {
                if self
                    .worker
                    .try_send((req.number, crate::runtime::Job::Request(Box::new(dispatch))))
                    .is_ok()
                {
                    return Ok(());
                }
                BridgeReply::failure(view, req.number, &DesktopError::HostHook("busy"))
            }
            Err(err) => BridgeReply::failure(view, req.number, &err),
        };
        deliver(web, "reply", &reply)
    }

    fn local(&mut self, req: &BridgeRequest, reply: &mut BridgeReply) -> Result<()> {
        if req.operation == BridgeOperation::HostUpdateStatus && self.ready {
            reply
                .data
                .insert("auto_apply".into(), json!(self.updater.idle_setting(None)?));
        }
        match req.operation {
            BridgeOperation::Subscribe => self.subscription.send_replace(true),
            BridgeOperation::Unsubscribe => self.subscription.send_replace(false),
            _ => false,
        };
        if req.operation == BridgeOperation::HostWindowGeometry {
            let geometry = self.bridge.transport().config().window();
            self.state.update(|c| Ok(c.with_window(geometry)?))?;
        }
        if req.operation != BridgeOperation::Place {
            return Ok(());
        }
        self.place(req.field("place"), reply)
    }

    fn update_place(&self, value: &str, reply: &mut BridgeReply) -> Result<()> {
        match value {
            "update:workspace" => self.updater.rendered()?,
            "update:auto:on" | "update:auto:off" => {
                let enabled = self.updater.idle_setting(Some(value == "update:auto:on"))?;
                reply.data.insert("auto_apply".into(), json!(enabled));
            }
            _ => {}
        }
        Ok(())
    }

    fn place(&mut self, value: &str, reply: &mut BridgeReply) -> Result<()> {
        match value {
            "desktop-ready" => self.ready = true,
            "reconnect" if self.ready => crate::settings::dispatch(
                crate::window::Action::Lifecycle(crate::platform::lifecycle::locked()),
            ),
            "smoke-rendered" => self.rendered = self.ready,
            "smoke-receipt" => self.confirmed = self.rendered,
            _ if self.ready => return self.desktop(value, reply),
            _ => {}
        }
        Ok(())
    }
    fn desktop(&mut self, value: &str, reply: &mut BridgeReply) -> Result<()> {
        let Some((kind, raw)) = value.split_once(':') else {
            return Ok(());
        };
        match kind {
            "capture-part" => self.draft_buffer.push(&self.state, raw, reply),
            "draft" => draft(&self.state, raw, reply),
            "window" => self.windows.receive(raw),
            "settings" => crate::settings::handle(&self.state, raw, reply),
            "update" => self.update_place(value, reply),
            _ => Ok(()),
        }
    }
}

pub(crate) use crate::drafts::draft;

pub(crate) fn dispatch_media_change(
    web: &WebView,
    bridge: &mut DesktopBridge,
    ready: bool,
    notice: &crate::media::MediaNotice,
) -> Result<()> {
    if !ready || bridge.is_closed() || !bridge.scope().allows_project(Some(&notice.project)) {
        return Ok(());
    }
    if let Some(event) = bridge.emit_change(
        &notice.project,
        "media_round",
        &notice.round_id,
        vec!["media".into()],
    ) {
        return deliver(web, "event", &event);
    }
    let script = crate::media::desk::change_event_script(&notice.project)?;
    web.evaluate_script(&script)?;
    Ok(())
}

fn deliver(web: &WebView, method: &str, value: &impl serde::Serialize) -> Result<()> {
    let text = serde_json::to_string(&serde_json::to_string(value)?)?;
    web.evaluate_script(&format!(
        "window.checklistDesktop?.{method}(JSON.parse({text}))"
    ))?;
    Ok(())
}
