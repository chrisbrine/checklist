use super::{Action, Settings, dispatch};
use anyhow::Result;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::cell::RefCell;

thread_local! {
    static CONTROLS:RefCell<Controls>=RefCell::default();
}

#[derive(Default)]
struct Controls {
    manager: Option<GlobalHotKeyManager>,
    key: Option<HotKey>,
    tray: Option<Tray>,
}

impl Controls {
    fn register(&mut self, key: Option<HotKey>) -> Result<()> {
        if key == self.key {
            return Ok(());
        }
        if self.manager.is_none() {
            self.manager = Some(GlobalHotKeyManager::new()?);
            GlobalHotKeyEvent::set_event_handler(Some(|event: GlobalHotKeyEvent| {
                if event.state() == HotKeyState::Pressed {
                    dispatch(Action::Capture)
                }
            }));
        }
        let manager = self.manager.as_ref().expect("registered");
        if let Some(new) = key {
            manager.register(new)?;
        }
        if let Some(old) = self.key
            && let Err(error) = manager.unregister(old)
        {
            if let Some(new) = key {
                let _ = manager.unregister(new);
            }
            return Err(error.into());
        }
        self.key = key;
        Ok(())
    }
}

pub fn apply(settings: &Settings) -> Result<()> {
    CONTROLS.with_borrow_mut(|controls| {
        let registration =
            controls.register(settings.shortcut.as_deref().map(str::parse).transpose()?);
        if settings.tray && controls.tray.is_none() {
            controls.tray = Some(create_tray()?);
        }
        if !settings.tray {
            controls.tray = None;
        }
        registration
    })
}

#[cfg(target_os = "linux")]
pub fn permission() -> &'static str {
    match notify_rust::get_capabilities() {
        Ok(names) if names.iter().any(|name| name == "actions") => {
            "Notification service available. Your desktop controls permission."
        }
        Ok(_) => "Notification service does not support opening alerts.",
        Err(_) => "Notification service unavailable.",
    }
}

#[cfg(windows)]
pub const APP_ID: &str = "org.checklist.app";

#[cfg(windows)]
pub fn permission() -> &'static str {
    use windows::UI::Notifications::{NotificationSetting, ToastNotificationManager};
    match ToastNotificationManager::CreateToastNotifierWithId(&APP_ID.into())
        .and_then(|notifier| notifier.Setting())
    {
        Ok(NotificationSetting::Enabled) => "Notifications allowed",
        Ok(NotificationSetting::DisabledByGroupPolicy) => "Notifications disabled by policy",
        Ok(_) => "Notifications disabled in Windows settings",
        Err(_) => "Notification status unavailable",
    }
}

const ITEMS: [(&str, Action); 6] = [
    ("Quick Capture", Action::Capture),
    ("New Ticket from Clipboard", Action::Clipboard),
    ("Open Checklist", Action::Show),
    ("New Window", Action::New),
    ("Reopen Last Workspace", Action::Reopen),
    ("Quit Checklist", Action::Quit),
];

#[cfg(target_os = "linux")]
struct Icon;
#[cfg(target_os = "linux")]
impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "checklist".into()
    }
    fn title(&self) -> String {
        "Checklist".into()
    }
    fn icon_name(&self) -> String {
        "view-task".into()
    }
    fn activate(&mut self, _: i32, _: i32) {
        dispatch(Action::Capture)
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        ITEMS
            .into_iter()
            .map(|(label, action)| {
                ksni::menu::StandardItem {
                    label: label.into(),
                    activate: Box::new(move |_| dispatch(action.clone())),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}
#[cfg(target_os = "linux")]
type Tray = ksni::blocking::Handle<Icon>;
#[cfg(target_os = "linux")]
fn create_tray() -> Result<Tray> {
    use ksni::blocking::TrayMethods;
    Ok(Icon.spawn()?)
}

#[cfg(windows)]
type Tray = tray_icon::TrayIcon;
#[cfg(windows)]
fn create_tray() -> Result<Tray> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    let menu = Menu::new();
    for (index, (label, _)) in ITEMS.iter().enumerate() {
        menu.append(&MenuItem::with_id(index.to_string(), label, true, None))?;
    }
    MenuEvent::set_event_handler(Some(|event: MenuEvent| {
        if let Ok(index) = event.id().as_ref().parse::<usize>()
            && let Some((_, action)) = ITEMS.get(index)
        {
            dispatch(action.clone())
        }
    }));
    Ok(tray_icon::TrayIconBuilder::new()
        .with_tooltip("Checklist")
        .with_menu(Box::new(menu))
        .with_icon(tray_icon::Icon::from_rgba(pixels(), 16, 16)?)
        .build()?)
}
pub fn active() -> bool {
    CONTROLS.with_borrow(|c| c.tray.is_some() || c.key.is_some())
}

#[cfg(windows)]
fn pixels() -> Vec<u8> {
    let mut pixels = vec![0; 16 * 16 * 4];
    for y in 0..16usize {
        for x in 0..16usize {
            let check = (3..8).contains(&x) && (y.abs_diff(x + 5) < 2)
                || (7..14).contains(&x) && y.abs_diff(19 - x) < 2;
            let color = if check { [255; 4] } else { [30, 100, 176, 255] };
            let i = (y * 16 + x) * 4;
            pixels[i..i + 4].copy_from_slice(&color);
        }
    }
    pixels
}
