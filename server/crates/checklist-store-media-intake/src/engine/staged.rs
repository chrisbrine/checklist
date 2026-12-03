//! Expiring, scope-bound selection pages stored in the shared query snapshot tables.

use super::{Admission, Fault, Record, page, rule, wire::Selection};
use checklist_store_core::Error;
use ring::{aead, digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
pub(super) struct Staged {
    nonce: Uuid,
    pub(super) pages: u32,
    pub(super) item_count: u64,
    issued_at: i64,
    pub(super) observed: String,
}

pub(super) struct Window<'a> {
    pub(super) key: &'a aead::LessSafeKey,
    pub(super) scope: Value,
    issuer: digest::Digest,
}

impl<'a> Window<'a> {
    pub(super) fn new(
        key: &'a aead::LessSafeKey,
        auth: &Admission,
        round: &Record,
        context: &str,
    ) -> Self {
        Self {
            key,
            scope: json!([
                "publication-staged-v2",
                auth.binding,
                round.id(),
                round.revision(),
                context
            ]),
            issuer: digest::digest(&digest::SHA256, &super::canonical(&auth.binding)),
        }
    }

    pub(super) fn open(&self, token: &str) -> Result<Staged, Fault> {
        let state: Staged = page::open(self.key, &self.scope, token)?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if !(now - page::MAX_CURSOR_AGE..=now).contains(&state.issued_at) {
            return Err(rule("CURSOR_RESET"));
        }
        Ok(state)
    }

    fn id(&self, state: &Staged, ordinal: u32) -> (Uuid, digest::Digest) {
        let query = digest::digest(
            &digest::SHA256,
            &super::canonical(&json!([self.scope, state.nonce])),
        );
        let mut input = [0; 36];
        input[..32].copy_from_slice(query.as_ref());
        input[32..].copy_from_slice(&ordinal.to_be_bytes());
        let digest = digest::digest(&digest::SHA256, &input);
        let id = Uuid::from_bytes(digest.as_ref()[..16].try_into().expect("UUID width"));
        (id, query)
    }

    pub(super) async fn load(
        &self,
        db: &mut PgConnection,
        state: &Staged,
        ordinal: u32,
    ) -> Result<Vec<Selection>, Fault> {
        let (id, query) = self.id(state, ordinal);
        let payload: Uuid = sqlx::query_scalar(
            "SELECT payload_id FROM checklist.query_snapshots WHERE id=$1 AND scope_sha256=$2
             AND query_sha256=$3 AND expires_at > statement_timestamp() FOR SHARE",
        )
        .bind(id)
        .bind(self.issuer.as_ref())
        .bind(query.as_ref())
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| rule("CURSOR_RESET"))?;
        let contents = checklist_store_admission::read_receipt_payload(db, payload).await?;
        super::wire::selection_entries(&contents).map_err(|_| rule("CANONICAL_RECORD_INVALID"))
    }

    // Queue admission rolls its application savepoint back. Carry the binding
    // into the real enqueue so the database can retain exactly this selection.
    pub(super) async fn admission(
        &self,
        db: &mut PgConnection,
        state: &Staged,
    ) -> Result<Value, Fault> {
        self.load(db, state, state.pages - 1).await?;
        let (_, query) = self.id(state, 0);
        let hex = |bytes: &[u8]| -> String {
            use std::fmt::Write as _;
            let mut value = String::with_capacity(64);
            for byte in bytes {
                write!(&mut value, "{byte:02x}").expect("write to string");
            }
            value
        };
        Ok(
            json!({"scope":hex(self.issuer.as_ref()),"query":hex(query.as_ref()),
            "pages":state.pages,"preview_expires_at":state.issued_at + page::MAX_CURSOR_AGE}),
        )
    }

    pub(super) fn admitted(&self, token: &str) -> Result<Staged, Fault> {
        page::unseal(self.key, &self.scope, token).map(|(state, _)| state)
    }

    pub(super) async fn append(
        &self,
        db: &mut PgConnection,
        mut state: Staged,
        items: Vec<Selection>,
    ) -> Result<String, Fault> {
        if state.pages > 0 {
            let last = self.load(db, &state, state.pages - 1).await?;
            if last.last().expect("nonempty page").item_id >= items[0].item_id {
                return Err(rule("INVALID_INPUT"));
            }
        }
        let (id, query) = self.id(&state, state.pages);
        let bytes = serde_json::to_vec(&items).map_err(|_| Error::InvalidInput)?;
        let hash = digest::digest(&digest::SHA256, &bytes);
        // Serialize retries of an append. A conflicting continuation never overwrites its page.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 307))")
            .bind(id.to_string())
            .execute(&mut *db)
            .await?;
        let present: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT p.sha256::bytea FROM checklist.query_snapshots s
             JOIN checklist.payloads p ON p.id=s.payload_id WHERE s.id=$1 AND s.scope_sha256=$2
             AND s.query_sha256=$3 AND s.expires_at > statement_timestamp()",
        )
        .bind(id)
        .bind(self.issuer.as_ref())
        .bind(query.as_ref())
        .fetch_optional(&mut *db)
        .await?;
        match present {
            Some(existing) if existing != hash.as_ref() => return Err(rule("CURSOR_RESET")),
            Some(_) => {}
            None => {
                self.save_page(
                    db,
                    PageWrite {
                        state: &state,
                        id,
                        query: &query,
                        bytes: &bytes,
                        hash: &hash,
                    },
                )
                .await?;
            }
        }
        state.pages = state
            .pages
            .checked_add(1)
            .ok_or_else(|| rule("CAPACITY_EXCEEDED"))?;
        state.item_count += items.len() as u64;
        page::seal(self.key, &self.scope, &state)
    }
    async fn save_page(&self, db: &mut PgConnection, write: PageWrite<'_>) -> Result<(), Fault> {
        let PageWrite {
            state,
            id,
            query,
            bytes,
            hash,
        } = write;
        sqlx::query(
                    "WITH expired AS (
                        DELETE FROM checklist.query_snapshots WHERE id IN (
                            SELECT id FROM checklist.query_snapshots WHERE expires_at<=statement_timestamp()
                            ORDER BY expires_at LIMIT 32 FOR UPDATE SKIP LOCKED)
                        RETURNING payload_id)
                     DELETE FROM checklist.payloads WHERE id IN (SELECT payload_id FROM expired)",
                ).execute(&mut *db).await?;
        const PART_BYTES: usize = 256 * 1024;
        let payload = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,$3,$4)",
        )
        .bind(payload)
        .bind(bytes.len() as i64)
        .bind(hash.as_ref())
        .bind(bytes.len().div_ceil(PART_BYTES) as i32)
        .execute(&mut *db)
        .await?;
        for (ordinal, part) in bytes.chunks(PART_BYTES).enumerate() {
            sqlx::query(
                "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES($1,$2,$3)",
            )
            .bind(payload)
            .bind(ordinal as i32)
            .bind(part)
            .execute(&mut *db)
            .await?;
        }
        sqlx::query(
                    "INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
                     VALUES($1,$2,$3,to_timestamp($4),$5)",
                ).bind(id).bind(self.issuer.as_ref()).bind(query.as_ref())
                    .bind((state.issued_at + page::MAX_CURSOR_AGE) as f64)
                    .bind(payload).execute(&mut *db).await?;
        Ok(())
    }
}

impl Staged {
    pub(super) fn first(observed: String) -> Self {
        Self {
            nonce: Uuid::new_v4(),
            pages: 0,
            item_count: 0,
            issued_at: time::OffsetDateTime::now_utc().unix_timestamp(),
            observed,
        }
    }
}

struct PageWrite<'a> {
    state: &'a Staged,
    id: Uuid,
    query: &'a digest::Digest,
    bytes: &'a [u8],
    hash: &'a digest::Digest,
}
