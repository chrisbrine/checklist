//! Exact number tokens and canonical JSON for the legacy move format.

use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Number, Value, value::RawValue};

pub mod archive;
pub mod budget;
pub mod event;
pub mod frame;
pub mod index;
pub mod inventory;
pub mod limits;
pub mod manifest;
pub mod measurement;
mod reader;
pub mod replay;
pub mod source;

type Result<T> = std::result::Result<T, &'static str>;

pub fn decode_value(text: &str) -> Result<Value> {
    reader::read(text, true)
}

/// Decode legacy JSON before applying the destination numeric range.
pub fn decode_source(text: &str) -> Result<Value> {
    reader::read(text, false)
}

fn number(text: &str) -> Result<Value> {
    if let Some(value) = integer(text) {
        return Ok(value);
    }
    let (digits, position, scale) = decimal_parts(text)?;
    if scale > limits::get("numeric_fractional_digits") as i64
        || (!digits.is_empty() && position > limits::get("numeric_integral_digits") as i64)
    {
        return Err("number outside PostgreSQL numeric");
    }
    Ok(exact_number(text))
}

fn integer(text: &str) -> Option<Value> {
    if text == "-0" {
        return None;
    }
    text.parse::<i64>()
        .map(Value::from)
        .or_else(|_| text.parse::<u64>().map(Value::from))
        .ok()
}

fn exact_number(text: &str) -> Value {
    // The reader has already validated the complete JSON number grammar.
    Value::Number(Number::from_string_unchecked(text.to_owned()))
}

fn source_number(token: &str) -> Value {
    integer(token).unwrap_or_else(|| exact_number(token))
}

fn parse<'de, T: Deserialize<'de>>(text: &'de str) -> Result<T> {
    serde_json::from_str(text).map_err(|_| "move row JSON")
}

pub fn frame(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| "move wire JSON")
}

/// Check the compact encoding and terminating newline of a JSONL frame.
pub fn matches_frame(value: &impl Serialize, raw: &[u8]) -> Result<bool> {
    Ok(raw.last() == Some(&b'\n') && frame(value)?.eq(&raw[..raw.len() - 1]))
}

/// Reject source NULs before sending a sealed frame to PostgreSQL.
pub fn validate_sealed_strings(raw: &[u8], key: &[Value], body: &Value) -> Result<()> {
    if raw.windows(6).any(|part| part == b"\\u0000")
        && (key.iter().any(contains_nul) || contains_nul(body))
    {
        return Err("U+0000 in sealed move row");
    }
    Ok(())
}

fn contains_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, item)| key.contains('\0') || contains_nul(item)),
        _ => false,
    }
}

pub fn payload(value: &Value) -> Result<Vec<u8>> {
    frame(&WireValue {
        value,
        normalize: true,
    })
}

pub fn same_payload(left: &Value, right: &Value) -> Result<bool> {
    Ok(left == right || payload(left)? == payload(right)?)
}

pub fn has_payload_fields(actual: &Value, expected: &Value) -> Result<bool> {
    let Some(expected) = expected.as_object() else {
        return Ok(false);
    };
    for (name, value) in expected {
        if !same_payload(&actual[name], value)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Use the same exact encoder for the JSON body of a sealed row and SQL values.
fn serialize_exact<S: Serializer>(
    value: &Value,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    exact(value).serialize(serializer)
}

/// Borrow a JSON value for serialization without rewriting its number tokens.
pub fn exact(value: &Value) -> WireValue<'_> {
    WireValue {
        value,
        normalize: false,
    }
}

#[derive(Clone, Copy)]
pub struct WireValue<'a> {
    value: &'a Value,
    normalize: bool,
}

impl<'a> WireValue<'a> {
    fn child(&self, value: &'a Value) -> Self {
        Self {
            value,
            normalize: self.normalize,
        }
    }

    fn atom<S: Serializer>(&self, output: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::Error as _;

        let Value::Number(number) = self.value else {
            return self.value.serialize(output);
        };
        let token = number.as_str();
        if !self.normalize || token != "-0" && (number.is_i64() || number.is_u64()) {
            return number.serialize(output);
        }
        let text = decimal(token).map_err(S::Error::custom)?;
        serde_json::from_str::<&RawValue>(&text)
            .map_err(S::Error::custom)?
            .serialize(output)
    }
}

impl Serialize for WireValue<'_> {
    fn serialize<S: Serializer>(&self, output: S) -> std::result::Result<S::Ok, S::Error> {
        match self.value {
            Value::Object(fields) => serialize_object(*self, fields, output),
            Value::Array(items) => output.collect_seq(items.iter().map(|item| self.child(item))),
            _ => self.atom(output),
        }
    }
}

fn serialize_object<'a, S: Serializer>(
    wire: WireValue<'a>,
    fields: &'a Map<String, Value>,
    output: S,
) -> std::result::Result<S::Ok, S::Error> {
    let mut members: Vec<_> = fields.iter().collect();
    members.sort_unstable_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
    output.collect_map(
        members
            .into_iter()
            .map(|(key, value)| (key, wire.child(value))),
    )
}

/// Use the same exact decimal value spelling as the independent verifier.
fn decimal(text: &str) -> Result<String> {
    let (digits, position, _) = decimal_parts(text)?;
    if digits.is_empty() {
        return Ok("0".into());
    }
    let sign = if text.starts_with('-') { "-" } else { "" };
    Ok(format!("{sign}{}", at_decimal_point(&digits, position)))
}

fn decimal_parts(text: &str) -> Result<(String, i64, i64)> {
    let text = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let coefficient = format!("{whole}{fraction}");
    let significant = coefficient.trim_start_matches('0');
    let digits = significant.trim_end_matches('0');
    let exponent = exponent
        .parse::<i32>()
        .ok()
        .filter(|exp| exp.unsigned_abs() <= (i32::MAX / 2) as u32)
        .ok_or("number outside PostgreSQL numeric")?;
    let exponent = i64::from(exponent);
    let position = whole.len() as i64 + exponent - (coefficient.len() - significant.len()) as i64;
    Ok((digits.into(), position, fraction.len() as i64 - exponent))
}

fn at_decimal_point(digits: &str, position: i64) -> String {
    match position {
        1..=21 => {
            let position = position as usize;
            let (left, right) = digits.split_at(position.min(digits.len()));
            if right.is_empty() {
                format!("{left:0<position$}")
            } else {
                format!("{left}.{right}")
            }
        }
        -5..=0 => format!("0.{}{digits}", "0".repeat((-position) as usize)),
        _ => {
            let (first, tail) = digits.split_at(1);
            let point = if tail.is_empty() { "" } else { "." };
            format!("{first}{point}{tail}e{:+}", position - 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_source, decode_value, exact, frame, payload};
    use serde_json::Value;

    #[test]
    fn source_and_stage_share_json_grammar_and_number_types() {
        for invalid in [
            r#"{"name":1,"name":2}"#,
            r#"{"name":1,"\u006eame":2}"#,
            r#"{"name":"\u0000"}"#,
            r#"{"\u0000":"name"}"#,
            r#"["\ud800"]"#,
            "[1,]",
            "01",
            "1 2",
        ] {
            assert!(decode_source(invalid).is_err(), "{invalid}");
            assert!(decode_value(invalid).is_err(), "{invalid}");
        }
        let deep = format!("{}null{}", "[".repeat(128), "]".repeat(128));
        assert!(decode_source(&deep).is_err());
        assert!(decode_value(&deep).is_err());

        let raw = r#"["\\u0000","\ud800\udc00",1.25,18446744073709551616,-0]"#;
        let value = decode_source(raw).unwrap();
        assert_eq!(
            frame(&exact(&value)).unwrap(),
            frame(&exact(&decode_value(raw).unwrap())).unwrap()
        );
        assert_eq!(value[0].as_str(), Some(r"\u0000"));
        assert_eq!(value[1].as_str(), Some("\u{10000}"));
        assert!(value.as_array().unwrap()[2..].iter().all(Value::is_number));
        assert!(decode_source("1e131072").is_ok());
        assert!(decode_value("1e131072").is_err());
    }

    #[test]
    fn numeric_tokens_survive_the_stage_and_sql_json_encoder() {
        let wire = r#"{"expires_at":1796155200.1234566,"metadata":[1.2345678901234568,1.2300E2,-0,18446744073709551616]}"#;
        let value = decode_value(wire).unwrap();
        assert_eq!(frame(&exact(&value)).unwrap(), wire.as_bytes());
        assert_eq!(serde_json::to_string(&exact(&value)).unwrap(), wire);
        let normalized = r#"{"expires_at":1796155200.1234566,"metadata":[1.2345678901234568,123,0,18446744073709551616]}"#;
        assert_eq!(payload(&value).unwrap(), normalized.as_bytes());
        assert!(decode_value(r#"{"metadata":"\u0000number:3.14"}"#).is_err());
    }

    #[test]
    fn numeric_limits_match_the_postgresql_numeric_range() {
        for text in [
            "1e131071",
            "1e-16383",
            "0e131072",
            "0e1073741823",
            "1E+00000000001",
        ] {
            assert!(decode_value(text).is_ok(), "{text}");
        }
        for text in ["1e131072", "1e-16384", "0e1073741824", "1.0e-16383"] {
            assert!(decode_value(text).is_err(), "{text}");
        }
    }

    #[test]
    fn restored_backup_proof_matches_inline_and_split_numeric_payloads() {
        use super::{has_payload_fields, same_payload};

        let source = decode_value(r#"{"checks":[1.2300E2,1e-6,-0,18446744073709551616]}"#).unwrap();
        let inline =
            decode_value(r#"{"checks": [123.00, 0.000001, 0, 18446744073709551616]}"#).unwrap();
        let split = decode_value(std::str::from_utf8(&payload(&source).unwrap()).unwrap()).unwrap();
        let changed =
            decode_value(r#"{"checks":[123,0.000001,0,"18446744073709551616"]}"#).unwrap();
        assert!(same_payload(&inline, &source).unwrap());
        assert!(same_payload(&split, &source).unwrap());
        assert!(!same_payload(&changed, &source).unwrap());
        assert!(has_payload_fields(&inline, &source).unwrap());
        assert!(!has_payload_fields(&changed, &source).unwrap());
    }
}
