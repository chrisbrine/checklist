//! Work authority and reservation changes in an admitted transaction.

mod work;

pub use work::*;

use checklist_store_admission as admission;
use checklist_store_events as events;
use checklist_store_projects as projects;
use checklist_store_tickets as tickets;
use checklist_store_triage as triages;
