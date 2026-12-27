//! Display-only records for the versioned browser protocol.

use serde::{Deserialize, Serialize};

macro_rules! record {
    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, Serialize)]
        pub struct $name { $(pub $field: $ty,)* }
    };
    ($name:ident; $($field:ident: $ty:ty),* $(,)?) => {
        #[derive(Deserialize, Serialize)]
        pub struct $name { $(pub $field: $ty,)* }
    };
}

macro_rules! opt_record {
    ($name:ident {
        $($field:ident: $ty:ty),* $(,)?;
        $($opt:ident: $oty:ty),* $(,)?
        $(; $($priv_opt:ident: $poty:ty),* $(,)?)?
    }) => {
        #[derive(Deserialize, Serialize)]
        pub struct $name {
            $(pub $field: $ty,)*
            $(#[serde(default, skip_serializing_if = "Option::is_none")] pub $opt: Option<$oty>,)*
            $($(#[serde(default, skip_serializing_if = "Option::is_none")] $priv_opt: Option<$poty>,)*)?
        }
    };
}

mod change;
mod communication;
mod media;
mod projects;
mod requests;
mod ticket_records;
mod tickets;

pub use change::{Change, Projection};
pub use communication::*;
pub use media::*;
pub use projects::*;
pub use requests::*;
pub use ticket_records::*;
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
