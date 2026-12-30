use super::wire::page_limit;
use super::{Admission, Fault, Record, array, plans, rule, stored};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_intake::PAGE_BYTES;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use time::OffsetDateTime;

pub(super) const MAX_CURSOR_AGE: i64 = 86_400;

pub(super) async fn intake(
    db: &mut PgConnection,
    intake: &Record,
    args: &Value,
    auth: &Admission,
    key: &aead::LessSafeKey,
) -> Result<Value, Fault> {
    let limit = page_limit(args).map_err(rule)?;
    let scope = json!([
        "intake",
        auth.binding,
        intake.id(),
        intake.revision(),
        limit
    ]);
    let mut next = start(key, &scope, args["cursor"].as_str())?;
    let all = array(&intake.body["row_ids"]);
    if next > all.len() {
        return Err(rule("CURSOR_RESET"));
    }

    let mut projection = IntakePage::default();
    for id in all.iter().skip(next).take(limit) {
        let row = plans::scoped_row(db, intake, id).await?;
        if !projection.push(id, row.body)? {
            break;
        }
        next += 1;
    }
    let IntakePage {
        groups,
        rows,
        committed,
        remaining,
        skipped,
        ..
    } = projection;
    let mut result = intake.body.clone();
    let shape = result.as_object_mut().expect("intake record");
    for internal in [
        "plan_info",
        "record_references",
        "input",
        "captured_groups",
        "row_ids",
    ] {
        shape.remove(internal);
    }
    result["row_ids"] = json!(rows.iter().map(|row| &row["id"]).collect::<Vec<_>>());
    result["plan"] = plans::summary(db, intake).await?;
    result["groups"] = json!(groups);
    result["rows"] = json!(rows);
    result["committed_row_ids"] = json!(committed);
    result["remaining_row_ids"] = json!(remaining);
    result["skipped_row_ids"] = json!(skipped);
    result["row_count"] = json!(all.len());
    result["has_more"] = json!(next < all.len());
    result["next_cursor"] = continuation(key, &scope, next, next < all.len())?;
    Ok(result)
}

pub(super) fn start(
    key: &aead::LessSafeKey,
    scope: &Value,
    cursor: Option<&str>,
) -> Result<usize, Fault> {
    cursor
        .map(|cursor| open(key, scope, cursor))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn open<T: DeserializeOwned>(
    key: &aead::LessSafeKey,
    scope: &Value,
    cursor: &str,
) -> Result<T, Fault> {
    let (position, issued) = unseal(key, scope, cursor)?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if !(now - MAX_CURSOR_AGE..=now).contains(&issued) {
        return Err(rule("CURSOR_RESET"));
    }
    Ok(position)
}

pub(super) fn unseal<T: DeserializeOwned>(
    key: &aead::LessSafeKey,
    scope: &Value,
    cursor: &str,
) -> Result<(T, i64), Fault> {
    let invalid = || rule("CURSOR_RESET");
    let mut bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    let nonce = aead::Nonce::try_assume_unique_for_key(bytes.get(..12).ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let plain = key
        .open_in_place(nonce, aead::Aad::from(scope.to_string()), &mut bytes[12..])
        .map_err(|_| invalid())?;
    serde_json::from_slice(plain).map_err(|_| invalid())
}

pub(super) fn continuation(
    key: &aead::LessSafeKey,
    scope: &Value,
    offset: usize,
    more: bool,
) -> Result<Value, Fault> {
    if !more {
        return Ok(Value::Null);
    }
    seal(key, scope, offset).map(|token| json!(token))
}

pub(super) fn seal<T: Serialize>(
    key: &aead::LessSafeKey,
    scope: &Value,
    position: T,
) -> Result<String, Fault> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| rule("STORE_UNAVAILABLE"))?;
    let mut plain = serde_json::to_vec(&(position, OffsetDateTime::now_utc().unix_timestamp()))
        .map_err(|_| rule("STORE_UNAVAILABLE"))?;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(scope.to_string()),
        &mut plain,
    )
    .map_err(|_| rule("STORE_UNAVAILABLE"))?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &plain].concat()))
}

#[derive(Default)]
struct IntakePage {
    group_indices: BTreeMap<String, usize>,
    groups: Vec<Value>,
    rows: Vec<Value>,
    committed: Vec<Value>,
    remaining: Vec<Value>,
    skipped: Vec<Value>,
    projected_bytes: usize,
}
impl IntakePage {
    fn push(&mut self, id: &Value, mut row: Value) -> Result<bool, Fault> {
        // The frozen input bytes are already in the requested preview or the exact
        // managed version. Page metadata stays bounded even for one large source.
        for key in [
            "text",
            "columns",
            "path",
            "record_references",
            "import_command_id",
        ] {
            row.as_object_mut().expect("canonical record").remove(key);
        }
        let size = serde_json::to_vec(&row)
            .map_err(|_| rule("CANONICAL_RECORD_INVALID"))?
            .len();
        if self.projected_bytes + size > PAGE_BYTES && self.rows.is_empty() {
            return Err(rule("RESULT_TOO_LARGE"));
        }
        if self.projected_bytes + size > PAGE_BYTES {
            return Ok(false);
        }
        self.projected_bytes += size;
        if row["capture_state"] == "committed" {
            self.committed.push(id.clone());
        } else if row["disposition"] == "include" {
            self.remaining.push(id.clone());
        } else if row["disposition"] == "skip" {
            self.skipped.push(id.clone());
        }
        if row["disposition"] == "include" {
            self.record_included_group(&row, id)?;
        }
        self.rows.push(row);
        Ok(true)
    }

    fn record_included_group(&mut self, row: &Value, id: &Value) -> Result<(), Fault> {
        let group = stored(&row["group_id"])?;
        let index = *self
            .group_indices
            .entry(group.to_owned())
            .or_insert_with(|| {
                self.groups.push(json!({"group_id":group,"title":row["title"],"order":row["order"],"row_ids":[],"slot_ids":[]}));
                self.groups.len() - 1
            });
        self.groups[index]["row_ids"]
            .as_array_mut()
            .expect("IDs")
            .push(id.clone());
        self.groups[index]["slot_ids"]
            .as_array_mut()
            .expect("slots")
            .push(row["slot_id"].clone());
        Ok(())
    }
}
