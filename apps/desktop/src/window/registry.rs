mod checks;
use super::*;
use crate::{state::State, updater::Updater};
use std::collections::{BTreeMap, HashMap};
use tao::window::WindowId;

pub(super) type Route = BTreeMap<String, String>;
type Target = EventLoopWindowTarget<Input>;

pub(super) enum Input {
    Page(WindowId, Uuid, Signal),
    Native(Action),
}

#[derive(Clone)]
pub struct Proxy(WindowId, Uuid, EventLoopProxy<Input>);
impl Proxy {
    pub fn send_event(&self, signal: Signal) -> Result<(), ()> {
        self.2
            .send_event(Input::Page(self.0, self.1, signal))
            .map_err(|_| ())
    }
}

pub(super) struct Mounted {
    gui: WindowState,
    web: WebView,
    _context: WebContext,
    win: Window,
    capture: bool,
}
impl Mounted {
    fn show(&self) {
        self.win.set_visible(true);
        self.win.set_minimized(false);
        self.win.set_focus();
    }
}

pub(super) struct Manager {
    pub(super) windows: HashMap<WindowId, Mounted>,
    pub(super) shared: runtime::Shared,
    pub(super) scope: DesktopScope,
    pub(super) state: Arc<State>,
    pub(super) assets: Arc<Assets>,
    pub(super) updater: Updater,
    pub(super) views: Arc<()>,
    pub(super) profile: PathBuf,
    pub(super) proxy: EventLoopProxy<Input>,
    pub(super) smoke: bool,
    pub(super) checks: checks::Checks,
}

impl Manager {
    fn route(&self, action: Action) -> Result<Route> {
        let route = if action == Action::Reopen {
            self.state.load("last-workspace")?.unwrap_or_default()
        } else {
            Route::new()
        };
        Ok(action.destination(route, |project| self.scope.allows_project(Some(project))))
    }

    pub(super) fn create(
        &mut self,
        target: &Target,
        action: Action,
        probe: Option<Probe>,
    ) -> Result<()> {
        let capture = action == Action::Capture;
        if let Some(existing) = self
            .windows
            .values()
            .find(|w| (capture && w.capture) || (action == Action::Show && !w.capture))
        {
            existing.show();
            return Ok(());
        }
        if self.windows.len() >= 32 {
            eprintln!("Close a Checklist window before opening another.");
            return Ok(());
        }
        let mut build = builder(self.state.config().window());
        if capture {
            build = build
                .with_title("Quick Capture")
                .with_maximized(false)
                .with_inner_size(LogicalSize::new(570, 680))
                .with_always_on_top(true);
        }
        let win = build.build(target)?;
        let view = Uuid::new_v4();
        let proxy = Proxy(win.id(), view, self.proxy.clone());
        let route = self.route(action)?;
        let page = self.page(proxy.clone(), route, capture)?;
        let (web, context) = self.mount(&win, proxy, probe.as_ref(), capture)?;
        let gui = WindowState {
            page,
            entry: None,
            assets: self.assets.clone(),
            probe,
        };
        self.windows.insert(
            win.id(),
            Mounted {
                gui,
                web,
                win,
                capture,
                _context: context,
            },
        );
        Ok(())
    }

    fn mount(
        &self,
        win: &Window,
        proxy: Proxy,
        probe: Option<&Probe>,
        _capture: bool,
    ) -> Result<(WebView, WebContext)> {
        let view = proxy.1;
        let script = self.verification(ipc::bootstrap(view, probe));
        #[cfg(checklist_mac_bundle)]
        let script = script + "\n" + include_str!("../../../macos/Bridge/window.js");
        let mut context = WebContext::new(Some(self.profile.join("webview")));
        let web = mount(
            win,
            &mut context,
            self.assets.clone(),
            proxy.clone(),
            script,
        )?;
        #[cfg(checklist_mac_bundle)]
        Hooks::attach_window(&web, self.smoke, _capture);
        if probe.is_some() {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(45)).await;
                let _ = proxy.send_event(Signal::Timeout);
            });
        }
        Ok((web, context))
    }

    fn page(&self, proxy: Proxy, route: Route, capture: bool) -> Result<Page> {
        let mut hooks = Hooks::new(self.state.clone());
        hooks.updater = self.updater.clone();
        hooks.views = self.views.clone();
        let mut caps = ipc::capabilities();
        caps.start = route.clone();
        if self.smoke {
            caps.capabilities.push("background_events".into());
        }
        if capture {
            caps.place = "capture".into();
        }
        let view = proxy.1;
        let bridge = DesktopBridge::new(
            view,
            caps,
            self.scope.clone(),
            self.shared.current.borrow().clone(),
            Arc::new(hooks),
        )?;
        let (subscription, rx) = tokio::sync::watch::channel(false);
        Ok(Page {
            bridge,
            updater: self.updater.clone(),
            state: self.state.clone(),
            subscription,
            worker: runtime::start(self.shared.clone(), proxy, view, rx),
            ready: false,
            rendered: false,
            confirmed: false,
            draft_buffer: Default::default(),
            windows: Actions {
                route,
                action: None,
            },
        })
    }

    fn close(&mut self, id: WindowId) -> Result<bool> {
        let Some(window) = self.windows.get_mut(&id) else {
            return Ok(false);
        };
        window.gui.page.worker.close();
        if !window.capture {
            self.state
                .store("last-workspace", &window.gui.page.windows.route)?;
            let size = geometry(&window.win);
            if self.state.config().with_window(size).is_ok() {
                self.state.update(|c| Ok(c.with_window(size)?))?;
            }
        }
        self.windows.remove(&id);
        Ok(self.windows.is_empty() && !crate::settings::resident(&self.state)?)
    }

    fn input(&mut self, target: &Target, event: Input) -> Result<bool> {
        match event {
            Input::Page(_, _, Signal::Timeout) => {
                anyhow::bail!("smoke timeout at window {}", self.checks.phase())
            }
            Input::Native(Action::Notify(notice, request)) => {
                if self.scope.allows_project(notice.project_id.as_deref()) {
                    let _ = crate::settings::post(&self.state, &notice, request);
                }
            }
            Input::Native(Action::Quit) => return self.quit(),
            Input::Native(action) => self.create(target, action, None)?,
            Input::Page(id, view, signal) => {
                return self.page_signal(target, id, view, signal);
            }
        }
        Ok(false)
    }

    fn page_signal(
        &mut self,
        target: &Target,
        id: WindowId,
        view: Uuid,
        signal: Signal,
    ) -> Result<bool> {
        let Some(w) = self.windows.get_mut(&id) else {
            return Ok(false);
        };
        if w.gui.page.bridge.view() != view {
            return Ok(false);
        }
        checks::check_failure(self.smoke, &signal)?;
        if let Signal::Scope(ref projects) = signal {
            self.scope.replace_projects(projects.clone())?;
        }
        if w.gui.signal(&w.web, signal)? {
            return self.verified(target, id);
        }
        let action = w.gui.page.windows.action.take();
        let capture = w.capture;
        self.act(target, id, action, capture)
    }

    fn act(
        &mut self,
        target: &Target,
        id: WindowId,
        action: Option<Action>,
        capture: bool,
    ) -> Result<bool> {
        match action {
            Some(Action::Close) if self.smoke => return self.advance(target, id),
            Some(Action::Close) => return self.close(id),
            Some(Action::FinishQuit) if capture && self.smoke => return self.advance(target, id),
            Some(Action::FinishQuit) if capture => return Ok(true),
            Some(Action::Quit) => return self.quit(),
            Some(action) => self.create(target, action, None)?,
            None => {}
        }
        Ok(false)
    }

    fn quit(&mut self) -> Result<bool> {
        if let Some(w) = self
            .windows
            .values()
            .find(|w| w.capture && w.gui.page.ready)
        {
            w.show();
            w.web
                .evaluate_script("window.checklistCloseCapture?.(true)")?;
            return Ok(false);
        }
        Ok(true)
    }

    fn close_request(&mut self, window_id: WindowId) -> Result<bool> {
        if let Some(w) = self.windows.get(&window_id)
            && w.capture
            && w.gui.page.ready
        {
            w.web.evaluate_script("window.checklistCloseCapture?.()")?;
            return Ok(false);
        }
        self.close(window_id)
    }

    pub(super) fn event(&mut self, target: &Target, event: Event<'_, Input>) -> Result<bool> {
        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                return self.close_request(window_id);
            }
            Event::UserEvent(input) => return self.input(target, input),
            #[cfg(checklist_mac_bundle)]
            Event::Opened { urls } if !self.smoke => {
                self.create(target, Action::Capture, None)?;
                Hooks::open_files(
                    urls.iter()
                        .filter_map(|url| url.to_file_path().ok())
                        .collect(),
                );
            }
            #[cfg(checklist_mac_bundle)]
            Event::Reopen { .. } if !self.smoke => self.create(target, Action::Show, None)?,
            _ => {}
        }
        Ok(false)
    }
}
