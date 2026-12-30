//! Folder bindings of container conversations (CL-586) and how a folder is recognised after
//! a recreated container and a restart (CL-1027). All grants are fixture data.

#[path = "native_container/case.rs"]
pub mod case;
#[path = "container_folder/cases.rs"]
mod cases;
#[path = "native_container/claim.rs"]
pub mod claim;
pub use checklist_difftest_support::identity as fixtures;
#[path = "native_container/http.rs"]
pub mod http;
pub use checklist_difftest_support::identity::loopback as loopback;
