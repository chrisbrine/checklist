//! Offline move commands for the Checklist CLI.

use clap::{Arg, value_parser};
use std::path::PathBuf;

#[path = "move_tool/import/mod.rs"]
mod move_import;
#[path = "move_tool/export/mod.rs"]
mod move_tool;

pub use move_import::dispatch_import;
pub use move_tool::dispatch_export;

fn required_option(option: &'static str, value_name: &'static str) -> Arg {
    Arg::new(option)
        .long(option)
        .value_name(value_name)
        .required(true)
}

fn required_path(option: &'static str, value_name: &'static str) -> Arg {
    required_option(option, value_name).value_parser(value_parser!(PathBuf))
}
