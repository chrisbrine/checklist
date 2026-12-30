pub mod alerts;
use crate::{state::State, window::Action};
use anyhow::{Result, ensure};
use checklist_desktop_core::BridgeReply;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeSet, io::Write, sync::OnceLock};

#[cfg(any(target_os = "linux", windows))]
mod portable;
#[cfg(any(target_os = "linux", windows))]
use portable as native;
#[cfg(checklist_mac_bundle)]
#[path = "../../macos/Bridge/preferences.rs"]
mod native;

static DISPATCH: OnceLock<Box<dyn Fn(Action) + Send + Sync>> = OnceLock::new();
pub fn dispatch(action: Action) {
    if let Some(send) = DISPATCH.get() {
        send(action)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    shortcut: Option<String>,
    tray: bool,
    alerts: bool,
    muted: BTreeSet<String>,
    zoom: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shortcut: Some(default_key().into()),
            tray: true,
            alerts: true,
            muted: BTreeSet::new(),
            zoom: 100,
        }
    }
}

fn default_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "Control+Alt+Meta+N"
    } else {
        "Control+Alt+N"
    }
}

impl Settings {
    fn validate(&self) -> Result<()> {
        ensure!(
            (70..=180).contains(&self.zoom) && self.zoom.is_multiple_of(10),
            "invalid zoom"
        );
        ensure!(
            self.muted.len() <= 2048 && self.muted.iter().all(|s| !s.is_empty() && s.len() <= 512),
            "invalid project"
        );
        if let Some(key) = &self.shortcut {
            let mut fields = key.split('+');
            let letter = fields.next_back().unwrap_or_default();
            let modifiers: Vec<_> = fields.collect();
            ensure!(
                letter.len() == 1
                    && letter.as_bytes()[0].is_ascii_uppercase()
                    && modifiers
                        .iter()
                        .any(|v| matches!(*v, "Control" | "Meta" | "Alt"))
                    && modifiers
                        == ["Control", "Alt", "Shift", "Meta"]
                            .into_iter()
                            .filter(|v| modifiers.contains(v))
                            .collect::<Vec<_>>(),
                "invalid shortcut"
            );
        }
        Ok(())
    }
    pub fn load(state: &State) -> Result<Self> {
        let saved = state.load::<Self>("preferences")?.unwrap_or_default();
        saved.validate()?;
        Ok(saved)
    }
    pub fn allows(&self, project: &str) -> bool {
        self.alerts && !self.muted.contains(project)
    }
}

pub fn install(state: &State, send: impl Fn(Action) + Send + Sync + 'static) -> Result<()> {
    ensure!(DISPATCH.set(Box::new(send)).is_ok(), "already installed");
    let settings = Settings::load(state)?;
    if native::apply(&settings).is_err() {
        eprintln!("Desktop shortcut or status icon unavailable");
    }
    Ok(())
}

fn save(state: &State, previous: &Settings, updated: &Settings) -> Result<()> {
    updated.validate()?;
    let changed = updated.shortcut != previous.shortcut || updated.tray != previous.tray;
    if changed && let Err(error) = native::apply(updated) {
        let _ = native::apply(previous);
        return Err(error);
    }
    if let Err(error) = state.store("preferences", updated) {
        if changed {
            let _ = native::apply(previous);
        }
        return Err(error);
    }
    Ok(())
}

fn export(settings: &Settings) -> Result<()> {
    if let Some(path) = rfd::FileDialog::new()
        .set_file_name("Checklist-diagnostics.json")
        .save_file()
    {
        let report = json!({"platform":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "version":env!("CARGO_PKG_VERSION"),"alerts":settings.alerts,"muted_count":settings.muted.len(),
            "global_shortcut":settings.shortcut.is_some(),"text_percent":settings.zoom});
        std::fs::File::create_new(path)?.write_all(&serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(())
}

impl Settings {
    fn change(&self, raw: &str) -> Result<Self> {
        let mut next = self.clone();
        match raw {
            "larger" => next.zoom = (self.zoom + 10).min(180),
            "smaller" => next.zoom = (self.zoom - 10).max(70),
            "actual" => next.zoom = 100,
            _ => {
                let fields: serde_json::Map<String, serde_json::Value> = serde_json::from_str(raw)?;
                let mut value = serde_json::to_value(self)?;
                for (key, field) in fields {
                    value[key] = field;
                }
                next = serde_json::from_value(value)?;
            }
        }
        next.validate()?;
        Ok(next)
    }
}

pub fn handle(state: &State, value: &str, reply: &mut BridgeReply) -> Result<()> {
    let mut settings = Settings::load(state)?;
    match value {
        "get" => {}
        "folder" => open::that_detached(state.folder())?,
        "diagnostics" => export(&settings)?,
        _ => {
            let next = settings.change(value)?;
            save(state, &settings, &next)?;
            settings = next;
        }
    }
    reply
        .data
        .insert("origin".into(), json!(state.config().origin()));
    reply.data.insert("settings".into(), json!(settings));
    reply.data.insert("defaultKey".into(), json!(default_key()));
    reply
        .data
        .insert("permission".into(), json!(native::permission()));
    Ok(())
}

#[cfg(all(target_os = "macos", not(checklist_mac_bundle)))]
mod native {
    pub fn apply(_: &super::Settings) -> anyhow::Result<()> {
        anyhow::bail!("Requires the signed app")
    }
    pub fn permission() -> &'static str {
        "Use the signed app"
    }
    pub fn active() -> bool {
        false
    }
}

pub fn resident(state: &State) -> Result<bool> {
    let settings = Settings::load(state)?;
    Ok(cfg!(checklist_mac_bundle)
        || (settings.tray || settings.shortcut.is_some()) && native::active())
}

pub fn notify(state: &State, notice: &checklist_desktop_core::NotificationRequest) -> Result<()> {
    post(state, notice, false)
}

pub fn post(
    state: &State,
    notice: &checklist_desktop_core::NotificationRequest,
    request: bool,
) -> Result<()> {
    let project = notice.project_id.clone().unwrap_or_default();
    if !Settings::load(state)?.allows(&project) {
        return Ok(());
    }
    let mut alert = notify_rust::Notification::new();
    alert
        .appname("Checklist")
        .summary(&notice.title)
        .body(&notice.body);
    #[cfg(checklist_mac_bundle)]
    return native::alert(&alert, notice, request);
    #[cfg(not(checklist_mac_bundle))]
    {
        use notify_rust::NotificationResponse;
        #[cfg(windows)]
        alert.app_id(native::APP_ID);
        let target = notice.task_id.clone().unwrap_or_default();
        let handle = alert.action("default", "Open").show()?;
        std::thread::spawn(move || {
            let _ = handle.wait_for_response(|response: &NotificationResponse| {
                if response.is_default_action()
                    || matches!(response, NotificationResponse::Action(key) if key == "default")
                {
                    dispatch(Action::Alert(project, target, request));
                }
            });
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_validation_and_project_filters() {
        let mut prefs = Settings::default();
        prefs.validate().unwrap();
        for shortcut in ["N", "Shift+N", "Control+Control+N", "Meta+Alt+X", "Meta+9"] {
            prefs.shortcut = Some(shortcut.into());
            assert!(prefs.validate().is_err());
        }
        prefs.shortcut = None;
        prefs.validate().unwrap();
        prefs.muted.insert("alpha".into());
        assert!(!prefs.allows("alpha"));
        assert!(prefs.allows("beta"));
        prefs.alerts = false;
        assert!(!prefs.allows("beta"));
        prefs.zoom = 181;
        assert!(prefs.validate().is_err());
    }
}
