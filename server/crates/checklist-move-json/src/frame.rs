//! Portable JSONL rows and typed text and integer fields.

use super::{
    Result,
    inventory::{Family, digest_text},
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Value, value::RawValue};
use std::io::{self, BufRead, Read};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    #[serde(
        deserialize_with = "decode_body",
        serialize_with = "super::serialize_exact"
    )]
    pub body: Value,
    pub disposition: String,
    pub key: Vec<Value>,
    pub revision: Value,
    pub source_epic_payload: Value,
    pub source_ordinal: Value,
}

fn decode_body<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Value, D::Error> {
    super::decode_value(<&RawValue>::deserialize(input)?.get()).map_err(D::Error::custom)
}

pub enum Order {
    Text(Vec<String>),
    Event(i64),
}

impl Line {
    pub fn read(family: &Family, raw: &[u8]) -> Result<Self> {
        let line: Self = serde_json::from_slice(raw).map_err(|_| "malformed JSON")?;
        line.order(&family.table)?;
        if !line.body.is_object()
            || !super::matches_frame(&line, raw)?
            || !family.counts.contains_key(&line.disposition)
        {
            return Err("noncanonical family line or disposition");
        }
        match family.table.as_str() {
            "records" => check_record(&line, family)?,
            "commands" => check_command(&line, family)?,
            "metadata" => check_metadata(&line, family)?,
            "events" => check_event(&line)?,
            "sqlite_sequence"
                if line.key[0] == "events" && decimal(text_key(&line.body["seq"])?)? >= 0 => {}
            "sqlite_sequence" => return Err("event allocation sequence"),
            _ => return Err("unexpected row family"),
        }
        line.check_proof(&family.table)?;
        Ok(line)
    }

    fn check_proof(&self, table: &str) -> Result<()> {
        if !matches!(table, "records" | "events") && !self.source_epic_payload.is_null() {
            return Err("unexpected Epic payload proof");
        }
        if matches!(table, "records" | "events")
            && !matches!(
                self.source_epic_payload.as_str(),
                Some("valid" | "invalid_payload" | "payload_too_large")
            )
        {
            return Err("missing Epic payload proof");
        }
        if table != "records" && !self.revision.is_null()
            || !matches!(table, "records" | "commands") && !self.source_ordinal.is_null()
        {
            return Err("unexpected row order or revision");
        }
        Ok(())
    }
    pub fn order(&self, table: &str) -> Result<Order> {
        if self.key.len()
            != if matches!(table, "commands" | "events") {
                2
            } else {
                1
            }
        {
            return Err("row key length");
        }
        if table == "events" {
            text_key(&self.key[1])?;
            return Ok(Order::Event(integer(&self.key[0])?));
        }
        self.key
            .iter()
            .map(|key| Ok(text_key(key)?.to_owned()))
            .collect::<Result<Vec<_>>>()
            .map(Order::Text)
    }

    pub fn ordinal(&self) -> Result<Option<i64>> {
        if self.source_ordinal.is_null() {
            return Ok(None);
        }
        decimal(text_key(&self.source_ordinal)?).map(Some)
    }

    pub fn storage_order(&self, table: &str) -> Result<Option<i64>> {
        if table == "records" {
            self.ordinal()
        } else {
            Ok(None)
        }
    }
}

fn check_record(line: &Line, family: &Family) -> Result<()> {
    let data = &line.body["data"];
    if !data.is_object()
        || data["id"] != line.key[0]
        || data["revision"].as_i64() != Some(integer(&line.revision)?)
        || integer(&line.revision)? <= 0
        || data["project_id"] != line.body["project_id"]
    {
        return Err("record identity or revision");
    }
    let ordered = matches!(
        family.label.as_str(),
        "project" | "status" | "tag" | "group" | "task" | "message" | "request" | "delivery"
    ) || (family.label == "storage_job" && data["cause"] == "media_round_delete");
    if ordered == line.source_ordinal.is_null() {
        return Err("source ordinal policy");
    }
    line.ordinal()?;
    Ok(())
}
fn check_metadata(line: &Line, family: &Family) -> Result<()> {
    let name = text_key(&line.key[0])?;
    let wrong_family = if family.label.ends_with(':') {
        name.strip_prefix(&family.label).is_none_or(str::is_empty)
    } else {
        name != family.label
    };
    if wrong_family {
        return Err("metadata key is in the wrong family");
    }
    if !line
        .body
        .as_object()
        .is_some_and(|body| body.contains_key("value"))
        || (line.disposition == "excluded" && !line.body["value"].is_null())
    {
        return Err("excluded metadata contains data");
    }
    Ok(())
}

fn check_command(line: &Line, family: &Family) -> Result<()> {
    if line.ordinal()?.is_none() {
        return Err("legacy command source ordinal");
    }
    if line.disposition != family.label || !line.body["result"].is_object() {
        return Err("legacy command envelope");
    }
    digest_text(text_key(&line.body["legacy_digest"])?)?;
    Ok(())
}

fn check_event(line: &Line) -> Result<()> {
    if integer(&line.key[0])? <= 0 {
        return Err("event sequence or UTC time");
    }
    text_key(&line.body["actor"])?;
    Ok(())
}

impl Order {
    pub fn precedes(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Text(a), Self::Text(b)) => a < b,
            (Self::Event(a), Self::Event(b)) => a < b,
            _ => false,
        }
    }
}

pub fn text_key(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("required text")
}

pub fn literal_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= super::limits::get("entity_id_bytes")
        && !value.contains('\0')
}

pub const POSTGRES_TEXT_BOUND: &str = "source identity cannot be represented in PostgreSQL";

pub fn postgres_text(value: &Value) -> Result<&str> {
    let value = text_key(value)?;
    literal_reference(value)
        .then_some(value)
        .ok_or(POSTGRES_TEXT_BOUND)
}

pub fn decimal(text: &str) -> Result<i64> {
    let number: i64 = text.parse().map_err(|_| "decimal integer")?;
    if number.to_string() != text {
        return Err("noncanonical decimal integer");
    }
    Ok(number)
}

pub fn integer(value: &Value) -> Result<i64> {
    value.as_i64().map_or_else(|| decimal(text_key(value)?), Ok)
}

pub fn sealed_identity(bytes: Vec<u8>) -> Result<Vec<u8>> {
    (bytes.len() <= super::limits::get("staged_identity_bytes"))
        .then_some(bytes)
        .ok_or("staged row identity exceeds its byte bound")
}

pub fn read_frame(input: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let limit = super::limits::get("sealed_line_bytes");
    let read = input.take((limit + 1) as u64).read_until(b'\n', line)?;
    if read > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(read != 0)
}

/// PostgreSQL binary COPY header for a stream of sealed source rows.
pub const COPY_HEADER: &[u8] = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0";

pub fn write_copy_row(
    output: &mut Vec<u8>,
    path: &str,
    ordinal: i64,
    identity: &[u8],
    source_order: Option<i64>,
    raw: &[u8],
) {
    output.extend_from_slice(&5i16.to_be_bytes());
    field(output, path.as_bytes());
    field(output, &ordinal.to_be_bytes());
    field(output, identity);
    if let Some(value) = source_order {
        field(output, &value.to_be_bytes());
    } else {
        output.extend_from_slice(&(-1i32).to_be_bytes());
    }
    field(output, raw);
}

fn field(output: &mut Vec<u8>, data: &[u8]) {
    output.extend_from_slice(&(data.len() as i32).to_be_bytes());
    output.extend_from_slice(data);
}
