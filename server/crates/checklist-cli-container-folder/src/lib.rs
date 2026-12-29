//! The host side of a bound container folder: the marks that recognise it, the question to
//! the server, the `project_workspace_bind` tool and the plain words for an agent whose
//! folder has no usable binding.

pub mod ask;
pub mod bind;
#[cfg(target_os = "linux")]
pub mod marks;
mod notice;

pub use notice::{EnrollRefusal, FolderNotice};
