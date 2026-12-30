//! Shared helpers for media round deletion and decision pagination.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_decisions::{entity, revision};
use checklist_store_media_authoring::{self as media, Admission, Fault, Record, get_record};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub fn rule(code: &'static str) -> Fault {
    Fault::rule(code)
}

pub fn string(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))
}

pub async fn get(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    arg: &Value,
) -> Result<Record, Fault> {
    get_record(db, project, family, entity(arg).map_err(rule)?).await
}

pub async fn round(db: &mut PgConnection, project: &str, args: &Value) -> Result<Record, Fault> {
    let round = get(db, project, media::ROUND, &args["round_id"]).await?;
    if matches!(round.body["state"].as_str(), Some("deleting" | "tombstone")) {
        return Err(rule("NOT_FOUND"));
    }
    Ok(round)
}

pub fn exact_revision(args: &Value, record: &Record) -> Result<(), Fault> {
    if revision(args).map_err(rule)? != record.revision() {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision": record.revision()}),
        ));
    }
    Ok(())
}

pub fn actor(auth: &Admission) -> Value {
    let mut value = json!({
        "actor": auth.principal,
        "actor_kind": if auth.owner { "owner" } else { "agent" },
        "origin": if auth.owner { "human_ui" } else { "agent_mcp" },
        "at": timestamp(),
    });
    if !auth.owner {
        value["session_id"] = json!(auth.issuer);
    }
    value
}

pub fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("UTC time")
}

pub fn page_limit(args: &Value, max: i64) -> Result<i64, Fault> {
    match args.get("limit") {
        None => Ok(max.min(50)),
        Some(v) => v
            .as_i64()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| rule("INVALID_INPUT")),
    }
}

pub fn seal_cursor(key: &aead::LessSafeKey, scope: &Value, position: i64) -> Result<String, Fault> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| rule("CURSOR_RESET"))?;
    let mut bytes = Vec::from(position.to_be_bytes());
    bytes.extend_from_slice(
        &time::OffsetDateTime::now_utc()
            .unix_timestamp()
            .to_be_bytes(),
    );
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(media::canonical::canonical(scope)),
        &mut bytes,
    )
    .map_err(|_| rule("CURSOR_RESET"))?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &bytes].concat()))
}

pub fn open_cursor(
    key: &aead::LessSafeKey,
    scope: &Value,
    args: &Value,
    initial: i64,
) -> Result<i64, Fault> {
    let Some(cursor) = args.get("cursor") else {
        return Ok(initial);
    };
    let reset = || rule("CURSOR_RESET");
    let encoded = cursor
        .as_str()
        .filter(|v| v.len() == 59)
        .ok_or_else(reset)?;
    let mut bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| reset())?;
    let (nonce, bytes) = bytes.split_at_mut(12);
    let clear = key
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| reset())?,
            aead::Aad::from(media::canonical::canonical(scope)),
            bytes,
        )
        .map_err(|_| reset())?;
    let position = i64::from_be_bytes(clear[..8].try_into().map_err(|_| reset())?);
    let created = i64::from_be_bytes(clear[8..].try_into().map_err(|_| reset())?);
    if position < 0
        || !(0..=86400).contains(
            &time::OffsetDateTime::now_utc()
                .unix_timestamp()
                .saturating_sub(created),
        )
    {
        return Err(reset());
    }
    Ok(position)
}
