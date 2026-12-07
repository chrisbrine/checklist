//! Message writes under the caller's admitted command transaction.
mod disposition;
mod persist;
mod reply;
mod send;
pub mod terminal_notes;

pub use disposition::{ack, pickup, waive};
pub use persist::{
    ProtectedMessage, ProtectedNote, append_protected, append_verdict, protected_note, rich_receipt,
};
pub(crate) use reply::ordinary_reply_scope;
pub use send::{NativeRefusalNotice, native_refusal_notice, send, ticket};

use crate::{
    input::*,
    mentions, records as reads, rich_content,
    write::{Actor, Write},
};
use checklist_domain::communication::{Audience, ProtectedNotice, Recipient};
use checklist_store_admission::{ReceiptBody, TransactionWork};
use checklist_store_core::Error;
use checklist_store_projects::{Fault, id, string};
use checklist_store_routing::routing;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
