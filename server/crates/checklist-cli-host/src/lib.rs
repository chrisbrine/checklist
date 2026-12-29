#[cfg(target_os = "macos")]
pub mod mac_machine;
#[cfg(any(target_os = "macos", test))]
#[path = "mac_machine/session_pool.rs"]
mod mac_session_pool;
#[cfg(unix)]
mod machine;
#[cfg(unix)]
pub mod passing;
pub mod shim;
#[cfg(unix)]
pub mod stdio;
#[cfg(windows)]
mod windows_credentials;
#[cfg(windows)]
pub use windows_credentials::WindowsCredentialStore;

#[cfg(target_os = "macos")]
pub use checklist_client::transport::process::{read_child_stdout_bounded, reap_child};
#[cfg(windows)]
pub use checklist_client::transport::win32;
#[cfg(unix)]
pub use machine::{Control, ProvisionedHost, inherited_stream};

pub fn validate_credential_name(name: &str) -> std::io::Result<()> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if name.is_empty()
        || name.len() > 128
        || matches!(name, "." | "..")
        || !name.bytes().all(allowed)
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}
