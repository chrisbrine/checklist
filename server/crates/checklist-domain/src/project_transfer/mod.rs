//! Portable project record types and validation. Imported data is never authority.

mod bundle;
mod portable;

pub use bundle::{Bundle, Entry, File, MAX_DOCUMENT, Stage, StagedFile, status_signature, strings};
pub use portable::{HISTORICAL, project_history};

use ring::digest;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Preview,
    Commit,
    Rollback,
    Receipt,
    Export,
}

impl Method {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Preview => "import_preview",
            Self::Commit => "import_commit",
            Self::Rollback => "import_rollback",
            Self::Receipt => "import_receipt_get",
            Self::Export => "export_project",
        }
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest::digest(&digest::SHA256, bytes).as_ref() {
        use std::fmt::Write;
        write!(hex, "{byte:02x}").expect("writing to a string cannot fail");
    }
    hex
}

pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn string(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= max && !text.contains('\0'))
}

pub fn relative_file(path: &str) -> bool {
    !path.contains(['\\', '\0', ':'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}
