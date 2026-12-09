//! JSON syntax admission for request frames and standalone documents.

use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use std::{borrow::Cow, fmt};

pub mod mcp;

const NUMBER_MARKER: &str = "$serde_json::private::Number";
const RAW_VALUE_MARKER: &str = "$serde_json::private::RawValue";

/// Deserializes one complete JSON value without building a value tree.
pub struct JsonSyntax;

impl<'de> Deserialize<'de> for JsonSyntax {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The ordinary string decoder checks Unicode escapes and surrogate pairs.
        deserializer.deserialize_any(SyntaxVisitor)
    }
}
struct SyntaxVisitor;

impl<'de> Visitor<'de> for SyntaxVisitor {
    type Value = JsonSyntax;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
        value
            .is_finite()
            .then_some(JsonSyntax)
            .ok_or_else(|| E::custom("number out of range"))
    }

    fn visit_str<E: Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<JsonSyntax>()?.is_some() {}
        Ok(JsonSyntax)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        match map.next_key::<JsonKey<'_>>()? {
            Some(JsonKey::Number) => {
                let text = map.next_value::<String>()?;
                finite_number::<A::Error>(&text)?;
                return Ok(JsonSyntax);
            }
            Some(JsonKey::Object(_)) => map.next_value::<JsonSyntax>()?,
            None => return Ok(JsonSyntax),
        };
        while map.next_entry::<ObjectKey<'_>, JsonSyntax>()?.is_some() {}
        Ok(JsonSyntax)
    }
}

/// Distinguishes actual object keys from serde_json's arbitrary-precision number token.
pub enum JsonKey<'a> {
    Object(Cow<'a, str>),
    Number,
}

impl<'de> Deserialize<'de> for JsonKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_newtype_struct("JsonObjectKey", KeyVisitor)
    }
}

struct KeyVisitor;

impl<'de> Visitor<'de> for KeyVisitor {
    type Value = JsonKey<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object key or number marker")
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, key: D) -> Result<Self::Value, D::Error> {
        ObjectKey::deserialize(key).map(|key| JsonKey::Object(key.0))
    }

    fn visit_borrowed_str<E: Error>(self, marker: &'de str) -> Result<Self::Value, E> {
        // Real JSON keys call visit_newtype_struct even with this literal name.
        if marker == NUMBER_MARKER {
            Ok(JsonKey::Number)
        } else {
            Err(E::custom("invalid number marker"))
        }
    }
}

pub struct ObjectKey<'a>(pub Cow<'a, str>);

impl<'de> Deserialize<'de> for ObjectKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(ObjectKeyVisitor)
    }
}

struct ObjectKeyVisitor;

impl<'de> Visitor<'de> for ObjectKeyVisitor {
    type Value = ObjectKey<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object key")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<Self::Value, E> {
        checked_key(Cow::Owned(key.to_owned()))
    }

    fn visit_borrowed_str<E: Error>(self, key: &'de str) -> Result<Self::Value, E> {
        checked_key(Cow::Borrowed(key))
    }
}

fn checked_key<E: Error>(key: Cow<'_, str>) -> Result<ObjectKey<'_>, E> {
    if matches!(key.as_ref(), NUMBER_MARKER | RAW_VALUE_MARKER) {
        return Err(E::custom("reserved JSON object key"));
    }
    Ok(ObjectKey(key))
}

pub fn decode<'a, T: Deserialize<'a>>(input: &'a [u8]) -> serde_json::Result<T> {
    serde_json::from_slice::<JsonSyntax>(input)?;
    serde_json::from_slice(input)
}

/// Checks an arbitrary-precision number token before exact-number decoding.
pub fn finite_number<E: Error>(token: &str) -> Result<(), E> {
    if !token.parse::<f64>().is_ok_and(f64::is_finite) {
        return Err(E::custom("number out of range"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::JsonSyntax;

    #[test]
    fn json_number_syntax_checks_every_token() {
        type NumberCase<'a> = (String, bool, Option<&'a str>, bool, Option<&'a str>);
        let fixture = include_str!("../../checklist-api-base/tests/fixtures/json-numbers.json");
        let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
        for (token, accepted, _, _, _) in cases {
            let nested = format!(r#"[{{"value":{token}}}]"#);
            assert_syntax(&token, accepted);
            assert_syntax(&nested, accepted);
        }
        assert_syntax(r#"{"same":1e400,"same":0}"#, false);
        assert_syntax(
            r#"{"1e400":"-1e400","value":"$serde_json::private::Number"}"#,
            true,
        );
    }

    fn assert_syntax(input: &str, accepted: bool) {
        assert_eq!(
            serde_json::from_str::<JsonSyntax>(input).is_ok(),
            accepted,
            "{input}"
        );
    }
}
