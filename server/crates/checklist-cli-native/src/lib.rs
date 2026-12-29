//! Protected native provider command and machine-host integration.

#[cfg(unix)]
#[path = "providers/codex_handoff/mod.rs"]
mod codex_handoff;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
mod desktop;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
mod desktop_providers {
    pub(crate) use checklist_cli_native_claude::desktop as claude;
    pub(crate) use checklist_cli_native_codex::desktop_providers as codex;
    pub(crate) use checklist_cli_native_proof::desktop::{
        Dispatch, DispatchError, Provider, Target,
    };
}
#[cfg(target_os = "macos")]
pub mod mac_supervisor;
#[cfg(any(target_os = "macos", test))]
#[path = "mac_supervisor/wake_loop.rs"]
mod mac_wake_loop;
#[cfg(any(target_os = "macos", test))]
#[path = "mac_supervisor/worker_pool.rs"]
mod mac_worker_pool;
mod machine_host;
#[path = "providers/codex_cli/mod.rs"]
mod providers;
#[cfg(all(unix, test))]
#[path = "providers/tests/t3/mod.rs"]
mod t3;

pub use machine_host::run as run_machine_host;
pub use providers::dispatch;
