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
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    platform::run_return::EventLoopExtRunReturn,
    window::{Window, WindowBuilder},
};
use uuid::Uuid;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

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
    proxy: EventLoopProxy<Signal>,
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
        #[cfg(checklist_mac_bundle)]
        Hooks::verify_window()?;
        let real = probe.verified.is_none();
        let verified = probe
            .verified
            .as_ref()
            .map_or(self.page.confirmed, |v| v.load(Ordering::Acquire));
        let passed = verified && self.page.confirmed;
        let report = json!({"platform":std::env::consts::OS,"bundle_sha256":self.assets.digest,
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

pub fn run(
    session: Session,
    scope: DesktopScope,
    assets: Assets,
    profile: PathBuf,
    probe: Option<Probe>,
    bundle: PathBuf,
) -> Result<()> {
    let mut event_loop = EventLoopBuilder::<Signal>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let state = session.state.clone();
    let win = builder(state.config().window()).build(&event_loop)?;
    let view = Uuid::new_v4();
    let hooks = Hooks::new(state.clone());
    let hooks = hooks.with_updates(&profile, bundle, &assets.digest, probe.is_none())?;
    let updater = hooks.updater.clone();
    let bridge = DesktopBridge::new(
        view,
        ipc::capabilities(),
        scope,
        session.transport.clone(),
        Arc::new(hooks),
    )?;
    let (subscription, rx) = tokio::sync::watch::channel(false);
    let worker = runtime::start(session, proxy.clone(), view, rx);
    let page = Page {
        updater,
        bridge,
        state: state.clone(),
        worker,
        subscription,
        ready: false,
        rendered: false,
        confirmed: false,
    };
    let assets = Arc::new(assets);
    let script = ipc::bootstrap(view, probe.as_ref());
    #[cfg(checklist_mac_bundle)]
    let script = script + "\n" + include_str!("../../macos/Bridge/window.js");
    let mut context = WebContext::new(Some(profile.join("webview")));
    let web = mount(&win, &mut context, assets.clone(), proxy.clone(), script)?;
    #[cfg(checklist_mac_bundle)]
    Hooks::attach_window(&web, probe.is_some());
    if probe.is_some() {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(35)).await;
            let _ = proxy.send_event(Signal::Timeout);
        });
    }
    let gui = WindowState {
        page,
        entry: None,
        assets,
        probe,
    };
    drive(gui, web, win, &mut event_loop)
}
fn drive(
    mut gui: WindowState,
    web: WebView,
    win: Window,
    event_loop: &mut tao::event_loop::EventLoop<Signal>,
) -> Result<()> {
    let mut error = None;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::Wait;
        #[cfg(checklist_mac_bundle)]
        if gui.probe.is_none() && mac_event(&event, &win, flow) {
            return;
        }
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => exit_loop(flow),
            Event::UserEvent(signal) => match gui.signal(&web, signal) {
                Ok(false) => {}
                Ok(true) => exit_loop(flow),
                Err(e) => {
                    error = Some(e);
                    exit_loop(flow)
                }
            },
            _ => {}
        }
    });
    if gui.probe.is_none() {
        gui.page
            .state
            .update(|c| Ok(c.with_window(geometry(&win))?))?
    }
    let report = gui.finish();
    if let Some(e) = error {
        return Err(e);
    }
    report
}

// Keep the status item and global shortcut available when the window closes.
#[cfg(checklist_mac_bundle)]
fn mac_event(event: &Event<'_, Signal>, win: &Window, flow: &mut ControlFlow) -> bool {
    match event {
        Event::Opened { urls } => {
            let files = urls
                .iter()
                .filter_map(|url| url.to_file_path().ok())
                .collect();
            Hooks::open_files(files);
        }
        Event::Reopen { .. } => {
            win.set_visible(true);
            win.set_minimized(false);
            win.set_focus();
        }
        Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } => win.set_visible(false),
        Event::WindowEvent {
            event: WindowEvent::Destroyed,
            ..
        } => exit_loop(flow),
        _ => return false,
    }
    true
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
