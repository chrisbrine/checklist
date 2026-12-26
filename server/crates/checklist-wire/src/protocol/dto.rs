//! Display-only records for the versioned browser protocol.

use serde::{Deserialize, Serialize};

macro_rules! record {
    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, Serialize)]
        pub struct $name { $(pub $field: $ty,)* }
    };
}

mod change;
mod communication;
mod media;
mod projects;
mod requests;
mod tickets;

pub use change::{Change, Projection};
pub use communication::*;
pub use media::*;
pub use projects::*;
pub use requests::*;
pub use tickets::*;

#[derive(Deserialize, Serialize)]
pub struct Page<T> {
    pub schema_version: u8,
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    pub rows: Vec<T>,
    pub has_more: bool,
    #[serde(deserialize_with = "nullable")]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Detail<T> {
    pub schema_version: u8,
    pub item: T,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(decoder)
}

#[derive(Deserialize, Serialize)]
pub struct TriageMembers {
    #[serde(flatten)]
    pub page: Page<TicketSummary>,
    pub triage: Triage,
}
