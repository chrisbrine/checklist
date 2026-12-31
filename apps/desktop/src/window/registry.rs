mod checks;
mod mount;
use super::*;
use crate::{state::State, updater::Updater};
use std::collections::{BTreeMap, HashMap};
use tao::window::WindowId;

pub(super) type Route = BTreeMap<String, String>;
type Target = EventLoopWindowTarget<Input>;

pub(super) enum Input {
    Startup(String),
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
    pub(super) media: crate::media::MediaHub,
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
        let capture = matches!(action, Action::Capture | Action::Clipboard);
        let Some(clipboard) = self.import(&action, capture)? else {
            return Ok(());
        };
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
        let page = self.page(proxy.clone(), route, capture, clipboard)?;
        let (web, context) = self.mount(&win, proxy, probe.as_ref(), capture)?;
        let gui = WindowState {
            page,
            entry: None,
            assets: self.assets.clone(),
            probe,
        };
        let _ = self
            .media
            .set_window_visibility(view, mount::window_visibility(&win, None));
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

    fn close(&mut self, id: WindowId) -> Result<bool> {
        let Some(window) = self.windows.get_mut(&id) else {
            return Ok(false);
        };
        let view = window.gui.page.bridge.view();
        window.gui.page.worker.close();
        self.media.close_window(view);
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
            Input::Startup(_) => {}
            Input::Page(_, _, Signal::Timeout) => {
                anyhow::bail!("smoke timeout at window {}", self.checks.phase())
            }
            Input::Native(action) => return self.native_action(target, action),
            Input::Page(id, view, signal) => {
                return self.page_signal(target, id, view, signal);
            }
        }
        Ok(false)
    }

    fn native_action(&mut self, target: &Target, action: Action) -> Result<bool> {
        match action {
            Action::Notify(notice, request) => {
                if self.scope.allows_project(notice.project_id.as_deref()) {
                    let _ = crate::settings::post(&self.state, &notice, request);
                }
            }
            Action::Lifecycle(locked) => {
                let resumed = self.media.set_host_state(Some(locked), None);
                self.schedule_dwell_timers(resumed);
                self.shared.wake(locked);
            }
            #[cfg(checklist_mac_bundle)]
            Action::Activated => {
                let resumed = self.media.set_host_state(Some(false), None);
                self.schedule_dwell_timers(resumed);
                self.shared.activate(false);
            }
            #[cfg(checklist_mac_bundle)]
            Action::Occlusion(occluded) => {
                let resumed = self.media.set_host_state(None, Some(occluded));
                self.schedule_dwell_timers(resumed);
            }
            Action::Connection(issue) => self.connection(issue)?,
            Action::Quit => return self.quit(),
            action => self.create(target, action, None)?,
        }
        Ok(false)
    }

    fn connection(&mut self, issue: Option<crate::recovery::Issue>) -> Result<()> {
        for mounted in self.windows.values_mut() {
            let page = &mut mounted.gui.page;
            let message = serde_json::to_string(&issue.map(|issue| issue.message()))?;
            mounted
                .web
                .evaluate_script(&format!("window.checklistConnection?.({message})"))?;
            if issue.is_none() {
                let mut reset = checklist_client_transport::sse::Frame::default();
                reset.event = "reset".into();
                page.process(&mounted.web, Signal::Frame(reset))?;
            }
        }
        Ok(())
    }

    fn page_signal(
        &mut self,
        target: &Target,
        id: WindowId,
        view: Uuid,
        signal: Signal,
    ) -> Result<bool> {
        let Some(signal) = self.intercept_media_signal(id, view, signal)? else {
            return Ok(false);
        };
        let matches_view = self
            .windows
            .get(&id)
            .is_some_and(|w| w.gui.page.bridge.view() == view);
        if !matches_view {
            return Ok(false);
        }
        checks::check_failure(self.smoke, &signal)?;
        let live_media = self.before_page_signal(&signal)?;
        let w = self.windows.get_mut(&id).expect("verified window");
        let finished = w.gui.signal(&w.web, signal)?;
        if finished {
            return self.verified(target, id);
        }
        let action = w.gui.page.windows.action.take();
        let capture = w.capture;
        if let Some((project, round_id)) = live_media {
            self.broadcast_media_change(&crate::media::MediaNotice {
                project,
                round_id,
                source: Some(view),
            })?;
        }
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
            } => return self.close_request(window_id),
            Event::WindowEvent {
                window_id, event, ..
            } => self.handle_window_event(window_id, event),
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
