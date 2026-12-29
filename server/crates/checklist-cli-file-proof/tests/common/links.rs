use std::path::Path;

#[cfg(unix)]
pub(crate) fn create_dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
pub(crate) fn create_dir_link(target: &Path, link: &Path) {
    use checklist_cli_host::win32::fs::strip_verbatim;
    let dst = strip_verbatim(target);
    let src = strip_verbatim(link);
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([src.as_os_str(), dst.as_os_str()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "junction {} -> {} failed: {}",
        src.display(),
        dst.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}
