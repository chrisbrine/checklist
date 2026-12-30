use crate::capabilities::App;
use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
use std::{path::PathBuf, process::Command};

pub fn available() -> bool {
    [App::Codex, App::Claude, App::Gemini]
        .into_iter()
        .any(|app| installed(app).is_some())
}

pub fn picker_available() -> bool {
    #[cfg(any(target_os = "macos", windows))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    }
}

pub fn pick_media_files() -> Option<Vec<PathBuf>> {
    rfd::FileDialog::new()
        .set_title("Choose media files")
        .pick_files()
}

fn installed(app: App) -> Option<PathBuf> {
    application(app).into_iter().find(|path| {
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if cfg!(target_os = "macos") {
            meta.is_dir()
        } else {
            meta.is_file()
        }
    })
}

/// A native owner press is required even for a direct IPC request. Never
/// search PATH for a CLI, pass a URL, or forward page arguments.
pub fn open(app: App) -> bool {
    let Some(path) = installed(app) else {
        return false;
    };
    let approved = MessageDialog::new()
        .set_title("Checklist")
        .set_description(format!("Open {}?", app.name()))
        .set_buttons(MessageButtons::YesNo)
        .show();
    approved == MessageDialogResult::Yes && launch(path)
}

#[cfg(target_os = "macos")]
fn application(app: App) -> Vec<PathBuf> {
    vec![PathBuf::from("/Applications").join(format!("{}.app", app.name()))]
}

#[cfg(windows)]
fn application(app: App) -> Vec<PathBuf> {
    let name = app.name();
    let mut paths = vec![
        PathBuf::from(r"C:\Program Files")
            .join(name)
            .join(format!("{name}.exe")),
    ];
    if let Some(dir) = dirs::data_local_dir() {
        paths.push(dir.join("Programs").join(name).join(format!("{name}.exe")));
        paths.push(dir.join(name).join(format!("{name}.exe")));
    }
    paths
}

#[cfg(target_os = "linux")]
fn application(app: App) -> Vec<PathBuf> {
    let name = app.name().to_ascii_lowercase();
    vec![
        PathBuf::from("/opt").join(&name).join(&name),
        PathBuf::from("/opt").join(app.name()).join(name),
    ]
}

#[cfg(target_os = "macos")]
fn launch(path: PathBuf) -> bool {
    Command::new("/usr/bin/open")
        .arg("-a")
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(target_os = "macos"))]
fn launch(path: PathBuf) -> bool {
    use std::process::Stdio;
    let child = Command::new(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    true
}

pub fn open_item(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x02000000 | 0x00200000);
    }
    options.open(path)
}

pub fn pick(kind: &str) -> Option<(PathBuf, String)> {
    let folder = match kind {
        "either" => match MessageDialog::new()
            .set_title("Choose a reference")
            .set_description("Choose a folder instead of a file?")
            .set_buttons(MessageButtons::YesNoCancel)
            .show()
        {
            MessageDialogResult::Yes => true,
            MessageDialogResult::No => false,
            _ => return None,
        },
        "directory" => true,
        _ => false,
    };
    let dialog = rfd::FileDialog::new().set_title("Select an item inside the enrolled workspace");
    if folder {
        Some((dialog.pick_folder()?, "directory".into()))
    } else {
        Some((dialog.pick_file()?, "file".into()))
    }
}
