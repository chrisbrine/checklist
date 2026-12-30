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
}
