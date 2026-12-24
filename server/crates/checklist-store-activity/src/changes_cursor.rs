//! Opaque AEAD cursor codec and snapshot continuation builders for `changes_list` (CL-720).

use crate::changes::{
    ChangesAnchor, ChangesCursorOrigin, ChangesCursorState, ChangesScopeTarget, RETENTION_MODE,
    SnapshotWindow,
};
use crate::{Cursor, CursorKey};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

const CURSOR_VERSION: u8 = 1;
const CURSOR_PAYLOAD_LEN: usize = 18;
const LEGACY_PAGE_TOKEN_LEN: usize = 59;
const NO_SNAPSHOT_EPOCH: i64 = -1;

/// Seal a caller-scoped, versioned `changes_list` cursor payload via AES-256-GCM.
pub fn encode_changes_cursor(
    cursor: &Cursor<'_>,
    state: ChangesCursorState,
) -> Result<String, Error> {
    if state.after_seq < 0 {
        return Err(Error::Conflict);
    }
    let snapshot_epoch = state.snapshot_epoch.unwrap_or(NO_SNAPSHOT_EPOCH);
    if snapshot_epoch < NO_SNAPSHOT_EPOCH {
        return Err(Error::Conflict);
    }
    let mut payload = [0_u8; CURSOR_PAYLOAD_LEN];
    payload[0] = CURSOR_VERSION;
    payload[1] = state.origin as u8;
    payload[2..10].copy_from_slice(&state.after_seq.to_be_bytes());
    payload[10..18].copy_from_slice(&snapshot_epoch.to_be_bytes());
    cursor.seal_payload(&payload)
}

/// Open a versioned `changes_list` cursor, retaining compatibility with legacy 59-char page tokens.
pub fn decode_changes_cursor(
    cursor: &Cursor<'_>,
    token: &str,
) -> Result<ChangesCursorState, Error> {
    match cursor.open_payload(token) {
        Ok(bytes) => parse_cursor_payload(&bytes),
        Err(Error::CursorReset) if token.len() == LEGACY_PAGE_TOKEN_LEN => {
            let after_seq = cursor.open(token)?;
            Ok(ChangesCursorState {
                after_seq,
                origin: ChangesCursorOrigin::ChangesList,
                snapshot_epoch: None,
            })
        }
        Err(err) => Err(err),
    }
}

fn parse_cursor_payload(bytes: &[u8]) -> Result<ChangesCursorState, Error> {
    if bytes.len() != CURSOR_PAYLOAD_LEN || bytes[0] != CURSOR_VERSION {
        return Err(Error::CursorReset);
    }
    let origin = ChangesCursorOrigin::from_byte(bytes[1]).ok_or(Error::CursorReset)?;
    let after_seq = i64::from_be_bytes(bytes[2..10].try_into().map_err(|_| Error::CursorReset)?);
    let raw_epoch = i64::from_be_bytes(bytes[10..18].try_into().map_err(|_| Error::CursorReset)?);
    if after_seq < 0 || raw_epoch < NO_SNAPSHOT_EPOCH {
        return Err(Error::CursorReset);
    }
    let snapshot_epoch = (raw_epoch >= 0).then_some(raw_epoch);
    Ok(ChangesCursorState {
        after_seq,
        origin,
        snapshot_epoch,
    })
}

/// Mint an opaque `changes_list` continuation cursor bound to an exact authorized snapshot.
pub fn mint_changes_cursor(
    key: &CursorKey,
    authority_binding: &Value,
    target: ChangesScopeTarget<'_>,
    window: SnapshotWindow,
    origin: ChangesCursorOrigin,
) -> Result<String, Error> {
    let query_binding = target.cursor_binding(window.epoch, window.floor);
    let cursor = Cursor::new(
        key,
        window.now,
        "changes_list",
        authority_binding,
        &query_binding,
    )?;
    encode_changes_cursor(
        &cursor,
        ChangesCursorState {
            after_seq: window.head,
            origin,
            snapshot_epoch: Some(window.now),
        },
    )
}

/// Mint a `changes_continuation` payload inside an open `Lane::Snapshot` transaction.
///
/// When `authority_binding` is `None` (caller lacks `changes_list` permission), returns an
/// explicit non-fatal unavailable descriptor instead of failing the parent read.
pub async fn mint_snapshot_continuation(
    db: &mut PgConnection,
    authority_binding: Option<&Value>,
    key: &CursorKey,
    target: ChangesScopeTarget<'_>,
    origin: ChangesCursorOrigin,
) -> Result<Value, Error> {
    let Some(authority) = authority_binding else {
        return Ok(unavailable_continuation(
            target,
            origin,
            "changes_list_unavailable",
        ));
    };
    let (floor, head, epoch, now): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT event_floor, event_head, event_window_epoch,
                floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint
         FROM checklist.installation",
    )
    .fetch_one(db)
    .await?;
    let window = SnapshotWindow {
        floor,
        head,
        epoch,
        now,
    };
    let snapshot_at = format_snapshot_at(window.now);
    let token = mint_changes_cursor(key, authority, target, window, origin)?;
    Ok(build_snapshot_continuation(
        token,
        target,
        origin,
        &snapshot_at,
    ))
}

/// Build the structured `changes_continuation` payload returned by snapshot reads.
pub(crate) fn build_snapshot_continuation(
    cursor: String,
    target: ChangesScopeTarget<'_>,
    origin: ChangesCursorOrigin,
    snapshot_at: &str,
) -> Value {
    let mut args = target.changes_list_args();
    args["cursor"] = json!(cursor);
    let mut resume_args = target.changes_list_args();
    resume_args["start_from"] = json!(ChangesAnchor::LastResume.as_str());
    resume_args["cursor"] = json!(cursor);
    json!({
        "available": true,
        "tool": "changes_list",
        "anchor": ChangesAnchor::CurrentSnapshot.as_str(),
        "origin": origin.as_str(),
        "snapshot_at": snapshot_at,
        "cursor": cursor,
        "arguments": args,
        "resume_arguments": resume_args,
        "retention": RETENTION_MODE
    })
}

/// Build an explicit non-fatal `changes_continuation` descriptor when a caller lacks `changes_list`.
pub(crate) fn unavailable_continuation(
    target: ChangesScopeTarget<'_>,
    origin: ChangesCursorOrigin,
    reason: &str,
) -> Value {
    json!({
        "available": false,
        "tool": "changes_list",
        "origin": origin.as_str(),
        "scope": target.scope_descriptor(),
        "cursor": null,
        "reason": reason,
        "retention": RETENTION_MODE
    })
}

/// Format Unix seconds as a UTC RFC 3339 timestamp without requiring external time crates.
pub(crate) fn format_snapshot_at(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs = unix_secs.rem_euclid(86_400);
    let (h, m, s) = (secs / 3_600, (secs % 3_600) / 60, secs % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}
