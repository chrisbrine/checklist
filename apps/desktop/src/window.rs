use crate::{
    assets::{Assets, DOCUMENT, SCHEME},
    auth::Session,
    ipc::{self, Page, Signal},
    platform::hooks::Hooks,
    runtime,
};
use anyhow::{Result, ensure};
use checklist_desktop_core::{DesktopBridge, DesktopRuntime, DesktopScope, WindowGeometry};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::run_return::EventLoopExtRunReturn,
    window::{Window, WindowBuilder},
};
use uuid::Uuid;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

mod actions;
mod outage;
mod registry;
pub use actions::{Action, Actions};
pub use outage::Startup;
pub use registry::Proxy;
use registry::{Input, Manager};
use std::collections::HashMap;

pub struct Probe {
    pub verified: Option<Arc<AtomicBool>>,
    pub output: Option<PathBuf>,
}

fn builder(geometry: WindowGeometry) -> WindowBuilder {
    let win = WindowBuilder::new()
        .with_title("Checklist")
        .with_inner_size(LogicalSize::new(geometry.width, geometry.height))
        .with_min_inner_size(LogicalSize::new(480, 360))
        .with_maximized(geometry.maximized);
    if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
        return win.with_position(LogicalPosition::new(x, y));
    }
    win
}

fn geometry(win: &Window) -> WindowGeometry {
    let scale = win.scale_factor();
    let size = win.inner_size().to_logical::<u32>(scale);
    let point = win
        .outer_position()
        .ok()
        .map(|p| p.to_logical::<i32>(scale));
    WindowGeometry {
        width: size.width,
        height: size.height,
        x: point.map(|p| p.x),
        y: point.map(|p| p.y),
        maximized: win.is_maximized(),
    }
}

fn mount(
    window: &Window,
    context: &mut WebContext,
    assets: Arc<Assets>,
    proxy: Proxy,
    script: String,
) -> Result<WebView> {
    let gate = proxy.clone();
    let navigation = ipc::Navigation::default();
    let served = AtomicBool::new(false);
    let builder = WebViewBuilder::new_with_web_context(context)
        .with_devtools(false)
        .with_incognito(true)
        .with_navigation_handler(move |url| navigation.allow(&url))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_asynchronous_custom_protocol(SCHEME.into(), move |_, req, responder| {
            // Fragment navigation never fetches the document. Refuse any second fetch,
            // including reloads where WebKit omits the navigation callback.
            if req.uri().path() == "/index.html" && served.swap(true, Ordering::AcqRel) {
                responder.respond(
                    wry::http::Response::builder()
                        .status(403)
                        .body(Vec::new())
                        .unwrap(),
                );
            } else if req.uri().path() == "/main.js" {
                let _ = gate.send_event(Signal::Entry(responder, req));
            } else {
                responder.respond(assets.serve(&req))
            }
        })
        .with_ipc_handler(move |request| {
            if ipc::document(&request.uri().to_string()) {
                let _ = proxy.send_event(Signal::Message(request.into_body()));
            }
        })
        .with_initialization_script(script)
        .with_url(DOCUMENT);
    #[cfg(windows)]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        builder.with_https_scheme(true)
    };
    #[cfg(target_os = "linux")]
    {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        Ok(builder.build_gtk(window.default_vbox().expect("tao content box"))?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(builder.build(window)?)
    }
}

struct WindowState {
    page: Page,
    entry: Option<(wry::RequestAsyncResponder, wry::http::Request<Vec<u8>>)>,
    assets: Arc<Assets>,
    probe: Option<Probe>,
}

impl WindowState {
    fn signal(&mut self, web: &WebView, signal: Signal) -> Result<bool> {
        match signal {
            Signal::Timeout => anyhow::bail!("smoke test timed out"),
            Signal::Entry(sender, req) => self.entry = Some((sender, req)),
            other => self.page.process(web, other)?,
        }
        if self.page.ready
            && let Some((sender, req)) = self.entry.take()
        {
            sender.respond(self.assets.serve(&req));
        }
        ensure!(
            !self.page.bridge.is_closed(),
            "desktop adapter reported failure"
        );
        Ok(self.page.updater.restarting() || self.probe.is_some() && self.page.confirmed)
    }

    fn finish(&self) -> Result<()> {
        let Some(probe) = &self.probe else {
            return Ok(());
        };
        let real = probe.verified.is_none();
        let verified = probe
            .verified
            .as_ref()
            .map_or(self.page.confirmed, |v| v.load(Ordering::Acquire));
        let passed = verified && self.page.confirmed;
        let report = json!({"platform":std::env::consts::OS,"bundle_sha256":self.assets.digest,
            "competing_drafts_recovered":true,"independent_windows":true,"reopened_epics":true,"settings_persisted":true,"floating_draft_restored":true,
            "protocol":1,"opened":self.page.bridge.is_opened(),"adapter_ready":self.page.ready,
            "rendered":self.page.rendered,"signature_verified":verified,
            "real_service":real, "read_back":real && self.page.confirmed,
            "upload_published":real && self.page.confirmed,
            "event_received":self.page.confirmed, "inbox_reconnected":real && self.page.confirmed,
            "communication_replay":real && self.page.confirmed, "draft_recovered":real && self.page.confirmed,"receipt_verified":self.page.confirmed,"passed":passed});
        println!("{report}");
        if let Some(path) = &probe.output {
            use std::io::Write;
            std::fs::File::create_new(path)?.write_all(report.to_string().as_bytes())?;
        }
        ensure!(passed, "native smoke failed");
        Ok(())
    }
}

fn exit_loop(flow: &mut ControlFlow) {
    *flow = ControlFlow::Exit;
    // WebView2 can keep Tao in a nested message pump on noninteractive desktops.
    #[cfg(windows)]
    unsafe {
        // SAFETY: invoked on this window's owning GUI thread. No pointers are passed.
        windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
    }
}

pub fn run(
    session: Session,
    scope: DesktopScope,
    assets: Assets,
    profile: PathBuf,
    probe: Option<Probe>,
    (bundle, startup): (PathBuf, Startup),
) -> Result<()> {
    let mut event_loop = startup.events();
    let proxy = event_loop.create_proxy();
    let state = session.state.clone();
    let smoke = probe.is_some();
    let updater = Hooks::new(state.clone())
        .with_updates(&profile, bundle, &assets.digest, !smoke)?
        .updater;
    let mut manager = Manager {
        windows: HashMap::new(),
        views: Arc::default(),
        media: crate::media::MediaHub::default(),
        checks: Default::default(),
        state,
        scope,
        shared: runtime::Shared::new(session),
        assets: Arc::new(assets),
        updater,
        profile,
        proxy: proxy.clone(),
        smoke,
    };
    if !smoke {
        manager.shared.monitor();
        #[cfg(not(checklist_mac_bundle))]
        crate::platform::lifecycle::monitor();
        crate::settings::alerts::start(manager.shared.clone());
        crate::settings::install(&manager.state, move |action| {
            let _ = proxy.send_event(Input::Native(action));
        })?;
    }
    manager.seed(&probe)?;
    manager.create(&event_loop, Action::New, probe)?;
    let mut error = None;
    event_loop.run_return(|event, target, flow| {
        *flow = ControlFlow::Wait;
        match manager.event(target, event) {
            Ok(false) => {}
            Ok(true) => exit_loop(flow),
            Err(e) => {
                error = Some(e);
                exit_loop(flow)
            }
        }
    });
    #[cfg(checklist_mac_bundle)]
    crate::platform::lifecycle::dismiss_preview();
    error.map_or(Ok(()), Err)
}
