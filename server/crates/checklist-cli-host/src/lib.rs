#[cfg(target_os = "macos")]
pub mod mac_machine;
#[cfg(any(target_os = "macos", test))]
#[path = "mac_machine/session_pool.rs"]
mod mac_session_pool;
mod machine;
pub mod passing;
pub mod shim;
pub mod stdio;

#[cfg(target_os = "macos")]
pub use checklist_client::transport::process::{read_child_stdout_bounded, reap_child};
pub use machine::{Control, ProvisionedHost, inherited_stream};
