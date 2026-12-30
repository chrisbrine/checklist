use crate::{assets::DOCUMENT, events, state::State};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::sse::Frame;
use checklist_desktop_core::{
    BridgeCapabilities, BridgeDispatch, BridgeOperation, BridgeReply, BridgeRequest, DesktopBridge,
    DesktopError, DesktopRuntime, PageProject,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::mpsc;
use uuid::Uuid;
use wry::{RequestAsyncResponder, WebView, http::Request};

pub enum Signal {
    Message(String),
    Entry(RequestAsyncResponder, Request<Vec<u8>>),
    Reply(BridgeReply),
    Frame(Frame),
    Scope(Vec<PageProject>),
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
        capabilities: requests.clone(),
        requests,
        start: BTreeMap::new(),
        place: String::new(),
        modifier: modifier().into(),
    }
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
    pub updater: crate::updater::Updater,
    pub bridge: DesktopBridge,
    pub state: Arc<State>,
    pub worker: mpsc::Sender<(u64, BridgeDispatch)>,
    pub subscription: tokio::sync::watch::Sender<bool>,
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
            Signal::Entry(..) | Signal::Timeout => anyhow::bail!("unexpected window event"),
        }
        Ok(())
    }

    fn request(&mut self, web: &WebView, raw: &str) -> Result<()> {
        let view = self.bridge.view();
        let Some(req) = validated(raw, view) else {
            if let Some(reply) = self.bridge.reject_invalid(raw) {
                deliver(web, "reply", &reply)?;
            }
            return Ok(());
        };
        let reply = match self.bridge.prepare_request(raw) {
            Ok(BridgeDispatch::Reply(mut reply)) => {
                if self.local(&req, &mut reply).is_err() {
                    reply = BridgeReply::failure(
                        view,
                        req.number,
                        &DesktopError::HostHook("local state unavailable"),
                    );
                }
                reply
            }
            Ok(dispatch) => {
                if self.worker.try_send((req.number, dispatch)).is_ok() {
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
            v if self.ready && v.starts_with("update:") => self.update_place(v, reply)?,
            "smoke-rendered" => self.rendered = self.ready,
            "smoke-receipt" => self.confirmed = self.rendered,
            v if v.starts_with("draft:") => draft(&self.state, &v[6..], reply)?,
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn draft(state: &State, raw: &str, reply: &mut BridgeReply) -> Result<()> {
    let change: Value = serde_json::from_str(raw)?;
    let key = change["key"].as_str().context("missing field")?;
    ensure!(key.len() <= 2048, "invalid field");
    let mut drafts: BTreeMap<String, String> = state.load("drafts")?.unwrap_or_default();
    match &change["text"] {
        Value::Null => {
            reply.data.insert("text".into(), json!(drafts.get(key)));
            return Ok(());
        }
        Value::String(s) if change["clear"] == true => {
            if drafts.get(key) != Some(s) {
                return Ok(());
            }
            drafts.remove(key);
        }
        Value::String(s) if s.is_empty() => {
            drafts.remove(key);
        }
        Value::String(s) => {
            drafts.insert(key.into(), s.clone());
        }
        _ => anyhow::bail!("invalid draft"),
    }
    ensure!(drafts.len() <= 512, "too many drafts");
    state.store("drafts", &drafts)
}

fn deliver(web: &WebView, method: &str, value: &impl serde::Serialize) -> Result<()> {
    let text = serde_json::to_string(&serde_json::to_string(value)?)?;
    web.evaluate_script(&format!(
        "window.checklistDesktop?.{method}(JSON.parse({text}))"
    ))?;
    Ok(())
}
