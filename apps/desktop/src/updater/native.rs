use super::{archive::program, storage::Transaction};
#[cfg(any(unix, test))]
use anyhow::Context;
use anyhow::{Result, ensure};
use ring::digest;
use std::fs;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub fn installed() -> Result<PathBuf> {
    let path = std::env::current_exe()?.canonicalize()?;
    #[cfg(target_os = "macos")]
    let path = {
        let app = path.ancestors().nth(3).context("not an app bundle")?;
        ensure!(
            app.ends_with("Checklist.app") && program(app) == path,
            "not the installed app"
        );
        app.to_owned()
    };
    #[cfg(not(target_os = "macos"))]
    ensure!(
        path.ends_with(format!("checklist-desktop{}", std::env::consts::EXE_SUFFIX)),
        "unmanaged executable"
    );
    Ok(path)
}

pub fn digest(path: &Path) -> Result<String> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut input = File::open(path)?;
    let mut bytes = [0u8; 65536];
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            return Ok(hash
                .finish()
                .as_ref()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect());
        }
        hash.update(&bytes[..n]);
    }
}

pub fn verify(path: &Path) -> Result<String> {
    ensure!(!path.symlink_metadata()?.is_symlink(), "unexpected link");
    #[cfg(target_os = "macos")]
    super::mac::validate(path)?;
    digest(&program(path))
}

#[cfg(not(target_os = "macos"))]
fn switch(tx: &Transaction, forward: bool) -> Result<()> {
    let backup = tx.work().join("previous");
    let source = if forward {
        fs::hard_link(&tx.installed, &backup)?;
        tx.staged()
    } else {
        let rejected = tx.work().join("rejected");
        if !rejected.try_exists()? {
            fs::hard_link(&tx.installed, rejected)?;
        }
        backup
    };
    // Both names are on the installation volume. Windows releases the old
    // image only after the original process exits, so retry sharing violations.
    #[cfg(windows)]
    for _ in 0..100 {
        match fs::rename(&source, &tx.installed) {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) => {
                std::thread::sleep(std::time::Duration::from_millis(100))
            }
            Err(e) => return Err(e.into()),
        }
    }
    fs::rename(source, &tx.installed)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn switch(tx: &Transaction, _: bool) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let old = CString::new(tx.installed.as_os_str().as_bytes())?;
    let new = CString::new(tx.staged().as_os_str().as_bytes())?;
    // SAFETY: Both arguments are valid, live NUL-terminated filesystem paths.
    if unsafe { libc::renamex_np(old.as_ptr(), new.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

// Signed resource-only Mac releases may share the same executable digest.
pub fn exchanged(tx: &Transaction) -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(fs::metadata(&tx.installed)?.ino() != tx.original_inode)
    }
    #[cfg(not(target_os = "macos"))]
    Ok(tx.work().join("previous").try_exists()? && !tx.staged().try_exists()?)
}

pub fn swap(tx: &Transaction, forward: bool) -> Result<()> {
    let (before, after) = if forward {
        (&tx.original, &tx.candidate)
    } else {
        (&tx.candidate, &tx.original)
    };
    let source = if forward || cfg!(target_os = "macos") {
        tx.staged()
    } else {
        tx.work().join("previous")
    };
    ensure!(
        verify(&tx.installed)? == *before && verify(&source)? == *after,
        "installation changed"
    );
    switch(tx, forward)?;
    #[cfg(unix)]
    sync(tx)?;
    ensure!(verify(&tx.installed)? == *after, "installed image mismatch");
    Ok(())
}

#[cfg(unix)]
fn sync(tx: &Transaction) -> Result<()> {
    File::open(tx.work())?.sync_all()?;
    File::open(
        tx.installed
            .parent()
            .context("installation root unavailable")?,
    )?
    .sync_all()?;
    Ok(())
}

pub fn retire(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    ensure!(path.symlink_metadata()?.is_dir(), "unsafe work directory");
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        super::mac::guard_retirement(path)?;
        let mut context = trash::TrashContext::default();
        context.set_delete_method(DeleteMethod::NsFileManager);
        context.delete(path)?;
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    trash::delete(path)?;
    #[cfg(all(test, not(target_os = "macos")))]
    {
        // Native test jobs own only the fixture under fleet-task scratch.
        let trash = path.parent().context("missing fixture root")?.join("Trash");
        fs::create_dir_all(&trash)?;
        fs::rename(path, trash.join(uuid::Uuid::new_v4().to_string()))?;
    }
    Ok(())
}
