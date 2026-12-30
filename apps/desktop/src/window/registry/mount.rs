use super::*;
impl Manager {
    pub(super) fn import(
        &mut self,
        action: &Action,
        capture: bool,
    ) -> Result<Option<Option<crate::capabilities::Clipboard>>> {
        let clipboard = if *action == Action::Clipboard {
            match crate::capabilities::Clipboard::read() {
                Ok(c) => Some(c),
                Err(_) => {
                    rfd::MessageDialog::new().set_title("Quick Capture").set_description("Copy plain text before creating a ticket. Local paths cannot be imported.").show();
                    return Ok(None);
                }
            }
        } else {
            None
        };
        if let Some(existing) = self
            .windows
            .values_mut()
            .find(|w| (capture && w.capture) || (*action == Action::Show && !w.capture))
        {
            existing.show();
            if let Some(import) = clipboard {
                let id = import.id();
                existing.gui.page.clipboard = Some(import);
                existing
                    .web
                    .evaluate_script(&format!("window.checklistImportClipboard?.('{id}')"))?;
            }
            return Ok(None);
        }
        Ok(Some(clipboard))
    }
    pub(super) fn mount(
        &self,
        win: &Window,
        proxy: Proxy,
        probe: Option<&Probe>,
        _capture: bool,
    ) -> Result<(WebView, WebContext)> {
        let view = proxy.1;
        let script = self.verification(ipc::bootstrap(view, probe));
        #[cfg(checklist_mac_bundle)]
        let script = script + "\n" + include_str!("../../../../macos/Bridge/window.js");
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

    pub(super) fn page(
        &self,
        proxy: Proxy,
        route: Route,
        capture: bool,
        clipboard: Option<crate::capabilities::Clipboard>,
    ) -> Result<Page> {
        let mut hooks = Hooks::new(self.state.clone());
        hooks.updater = self.updater.clone();
        hooks.views = self.views.clone();
        let mut caps = if self.smoke {
            ipc::capabilities()
        } else {
            ipc::host_capabilities()
        };
        caps.start = route.clone();
        if let Some(import) = &clipboard {
            caps.start.insert("capture_clipboard".into(), import.id());
        }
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
            clipboard,
            bridge,
            updater: self.updater.clone(),
            state: self.state.clone(),
            subscription,
            worker: runtime::start(
                self.shared.clone(),
                proxy.clone(),
                view,
                rx,
                self.media.clone(),
            ),
            media: self.media.clone(),
            proxy,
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

    pub(super) fn intercept_media_signal(
        &mut self,
        id: WindowId,
        view: Uuid,
        signal: Signal,
    ) -> Result<Option<Signal>> {
        match signal {
            Signal::MediaBroadcast(notice) => {
                self.broadcast_media_change(&notice)?;
                Ok(None)
            }
            Signal::DwellTick => {
                self.tick_window_dwell(id, view);
                Ok(None)
            }
            other => Ok(Some(other)),
        }
    }

    pub(super) fn before_page_signal(
        &mut self,
        signal: &Signal,
    ) -> Result<Option<(String, String)>> {
        match signal {
            Signal::Frame(frame) => Ok(crate::events::media_change_project(frame)),
            Signal::Scope(projects) => {
                self.scope.replace_projects(projects.clone())?;
                self.media.retain_projects(projects);
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn handle_window_event(&mut self, window_id: WindowId, event: WindowEvent<'_>) {
        match event {
            WindowEvent::Focused(focused) => {
                self.sync_visibility(window_id, Some(focused), false);
                if focused && !self.smoke && !self.shared.link.borrow().online() {
                    self.shared.wake(crate::platform::lifecycle::locked());
                }
            }
            WindowEvent::Resized(size) => {
                self.sync_visibility(window_id, None, size.width == 0 || size.height == 0);
            }
            WindowEvent::Destroyed => {
                if let Some(w) = self.windows.get(&window_id) {
                    self.media.close_window(w.gui.page.bridge.view());
                }
            }
            _ => {}
        }
    }

    pub(super) fn broadcast_media_change(
        &mut self,
        notice: &crate::media::MediaNotice,
    ) -> Result<()> {
        for mounted in self.windows.values_mut() {
            let page = &mut mounted.gui.page;
            if mounted.capture || Some(page.bridge.view()) == notice.source {
                continue;
            }
            ipc::dispatch_media_change(&mounted.web, &mut page.bridge, page.ready, notice)?;
        }
        Ok(())
    }

    pub(super) fn sync_visibility(&self, id: WindowId, focused: Option<bool>, zero_size: bool) {
        let Some(w) = self.windows.get(&id) else {
            return;
        };
        let mut vis = window_visibility(&w.win, zero_size);
        if let Some(focused) = focused {
            vis.focused = focused;
        }
        self.media
            .set_window_visibility(w.gui.page.bridge.view(), vis);
    }

    pub(super) fn tick_window_dwell(&self, id: WindowId, view: Uuid) {
        if let Some(w) = self.windows.get(&id) {
            self.media
                .set_window_visibility(view, window_visibility(&w.win, false));
        }
        self.media.tick_dwells();
    }
}

pub(super) fn window_visibility(
    win: &Window,
    zero_size: bool,
) -> crate::media::dwell::WindowVisibility {
    crate::media::dwell::WindowVisibility {
        visible: win.is_visible(),
        focused: win.is_focused(),
        occluded: false,
        minimized: win.is_minimized() || zero_size,
    }
}
