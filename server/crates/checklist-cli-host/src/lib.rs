#[cfg(target_os = "macos")]
pub mod mac_machine;
mod machine;
pub mod shim;

pub use machine::{Control, ProvisionedHost, inherited_stream};
