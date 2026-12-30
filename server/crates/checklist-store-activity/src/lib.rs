//! Activity request and result types and cursor encoding.

mod changes;
mod changes_anchors;
mod changes_classify;
mod changes_cursor;
mod changes_guidance;
mod changes_query;
mod coverage;
mod history;
mod stream;

pub use changes::{
    ChangesAnchor, ChangesAnchorError, ChangesCursorOrigin, ChangesCursorState, ChangesReadQuery,
    ChangesScopeTarget, ParsedChangesQuery, ResolvedAnchorInfo, SnapshotWindow,
};
pub use changes_anchors::{AnchorResolution, AnchorScopeInput, resolve_anchor};
pub use changes_classify::{
    ChangeCategory, classify_kind, is_meaningful_project_event, summarize_delta,
};
pub use changes_cursor::{
    decode_changes_cursor, encode_changes_cursor, mint_changes_cursor, mint_snapshot_continuation,
};
pub use changes_query::{build_changes_reply, next_cursor_seq, parse_changes_query};
pub use coverage::{
    ActivityRequest, ActivitySubject, AuthorizeActivity, BrowserCoverage, Coverage,
};
pub use history::{HistoryQuery, HistorySubject};
pub use stream::{
    EventPage, ObservedEvents, PageBuffer, Start, StreamWakeScope, ticket_deltas,
    ticket_deltas_json,
};

use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_core::cursors::CipherKey;
use serde_json::Value;

/// The caller supplies a purpose-specific key from outside the database.
#[derive(Clone)]
pub struct CursorKey {
    version: u32,
    bytes: [u8; 32],
    cipher: CipherKey,
}

impl CursorKey {
    pub fn new(version: u32, bytes: [u8; 32]) -> Self {
        Self {
            version,
            bytes,
            cipher: CipherKey::new(&bytes),
        }
    }

    /// One-way fingerprint binding cursor-bearing validators to this key without exposing bytes.
    pub fn fingerprint(&self) -> Result<Digest, Error> {
        Ok(Digest::canonical(&(
            "checklist:cursor-key:v1",
            self.version,
            self.bytes,
        ))?)
    }
}

pub struct Cursor<'a> {
    key: &'a CursorKey,
    binding: String,
    now: i64,
}

impl<'a> Cursor<'a> {
    pub fn new(
        key: &'a CursorKey,
        now: i64,
        purpose: &str,
        authority: &Value,
        query: &Value,
    ) -> Result<Self, Error> {
        let binding = Digest::canonical(&(
            "checklist:activity:v1",
            key.version,
            purpose,
            authority,
            query,
        ))?;
        Ok(Self {
            key,
            binding: binding.to_string(),
            now,
        })
    }

    pub fn seal(&self, sequence: i64) -> Result<String, Error> {
        self.key.cipher.seal_page(sequence, &self.binding, self.now)
    }

    pub fn seal_stable(&self, sequence: i64) -> Result<String, Error> {
        let bucket = self.now.div_euclid(3600) * 3600;
        self.key
            .cipher
            .seal_stable_page(sequence, &self.binding, bucket)
    }

    pub fn open(&self, token: &str) -> Result<i64, Error> {
        self.key.cipher.open_page(token, &self.binding, self.now)
    }

    pub fn seal_payload(&self, payload: &[u8]) -> Result<String, Error> {
        self.key
            .cipher
            .seal_payload(payload, &self.binding, self.now)
    }

    pub fn seal_stable_payload(&self, payload: &[u8]) -> Result<String, Error> {
        let bucket = self.now.div_euclid(3600) * 3600;
        self.key
            .cipher
            .seal_stable_payload(payload, &self.binding, bucket)
    }

    pub fn open_payload(&self, token: &str) -> Result<Vec<u8>, Error> {
        self.key.cipher.open_payload(token, &self.binding, self.now)
    }
}

pub mod health;
pub mod health_state;
