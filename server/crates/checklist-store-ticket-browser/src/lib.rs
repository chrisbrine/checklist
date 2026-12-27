//! Browser and owner-web Tickets, Triages, Epics, ticket sections and history read projections.

pub mod facets;
pub mod groups;
pub mod history;
pub mod tickets;

pub use tickets::sources;

use serde_json::{Value, json};

pub struct PageWindow {
    pub offset: i64,
    pub cursor_bytes: Option<Vec<u8>>,
    pub limit: usize,
}

impl PageWindow {
    pub fn fetch(&self) -> i64 {
        self.limit as i64 + 1
    }
}

#[derive(Clone, Copy)]
pub struct ReaderRights<'a> {
    pub is_owner: bool,
    pub needs_you_projects: &'a [&'a str],
    pub can_read_agents: bool,
    pub can_read_needs_you: bool,
}

pub struct PageRows {
    pub rows: Vec<Value>,
    pub metadata: Value,
    pub keys: Option<Vec<Vec<u8>>>,
}

impl From<Vec<Value>> for PageRows {
    fn from(rows: Vec<Value>) -> Self {
        Self {
            rows,
            metadata: json!({}),
            keys: None,
        }
    }
}
