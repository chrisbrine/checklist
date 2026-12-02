//! Owned HTTP and tool registration fragment. The assembled registry registers
//! the shared group_membership command once for both Epics and Triages.

mod http;

pub use self::http::{COMMANDS, LIST_PATH};
