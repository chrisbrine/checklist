use checklist_store_core::Error;
use checklist_store_cursors::{open_payload, seal_payload};
use serde::{Deserialize, Serialize};

/// Exact total-order keyset position of one ticket or Triage unit in `ticket_page`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TicketCursor {
    #[serde(default)]
    pub(super) backward: bool,
    pub(super) kind_rank: i16,
    pub(super) triage_label: String,
    pub(super) group_id: String,
    pub(super) row_rank: i16,
    pub(super) archived: bool,
    pub(super) category_rank: i16,
    pub(super) group_label: String,
    pub(super) storage_order: i64,
    pub(super) updated_at: Option<String>,
    pub(super) priority_rank: i16,
    pub(super) sort_order: i64,
    pub(super) created_at: Option<String>,
    pub(super) ticket_key: String,
    pub(super) id: String,
    pub(super) project_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct KeyedUnit {
    pub project_id: String,
    pub id: Option<String>,
    pub group_id: Option<String>,
    pub group_matched: i64,
    pub cursor: TicketCursor,
}

impl TicketCursor {
    pub fn with_backward(&self, backward: bool) -> Self {
        let mut copy = self.clone();
        copy.backward = backward;
        copy
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        serde_json::to_vec(self).map_err(|_| Error::Conflict)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)
    }

    pub fn seal(&self, binding: &str, now: i64, key: &[u8]) -> Result<String, Error> {
        seal_payload(&self.to_bytes()?, binding, now, key)
    }

    pub fn open(token: &str, binding: &str, now: i64, key: &[u8]) -> Result<Self, Error> {
        let bytes = open_payload(token, binding, now, key)?;
        Self::from_bytes(&bytes)
    }
}

impl KeyedUnit {
    pub fn into_unit(self) -> (String, Option<String>, Option<String>, i64) {
        (self.project_id, self.id, self.group_id, self.group_matched)
    }
}
