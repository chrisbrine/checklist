//! JSON syntax admission for request frames and standalone documents.

use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use std::{borrow::Cow, collections::BTreeSet, fmt};

mod guard;
pub mod mcp;
mod scan;
mod strict;

pub use scan::{canonicalize_json, has_top_level_json_key, is_empty_json_object};
pub use strict::StrictJson;

const NUMBER_MARKER: &str = "$serde_json::private::Number";
const RAW_VALUE_MARKER: &str = "$serde_json::private::RawValue";

/// Deserializes one complete JSON value without building a value tree.
pub struct JsonSyntax;

impl<'de> Deserialize<'de> for JsonSyntax {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The ordinary string decoder checks Unicode escapes and surrogate pairs.
        deserializer.deserialize_any(SyntaxVisitor::<false>)
    }
}

/// Deserializes one complete JSON value, rejecting duplicate object keys at every depth.
pub struct UniqueJsonSyntax;

impl<'de> Deserialize<'de> for UniqueJsonSyntax {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(SyntaxVisitor::<true>)
            .map(|_| Self)
    }
}
struct SyntaxVisitor<const UNIQUE: bool>;
pub(super) struct Syntax<const UNIQUE: bool>;

impl<'de, const UNIQUE: bool> Deserialize<'de> for Syntax<UNIQUE> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(SyntaxVisitor::<UNIQUE>)
            .map(|_| Self)
    }
}

impl<'de, const UNIQUE: bool> Visitor<'de> for SyntaxVisitor<UNIQUE> {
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
        while seq.next_element::<Syntax<UNIQUE>>()?.is_some() {}
        Ok(JsonSyntax)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        match map.next_key::<JsonKey<'de>>()? {
            Some(JsonKey::Number) => {
                finite_number::<A::Error>(&map.next_value::<StrCow<'de>>()?.0)?
            }
            Some(JsonKey::Object(key)) => visit_object::<A, UNIQUE>(map, key)?,
            None => {}
        }
        Ok(JsonSyntax)
    }
}

fn visit_object<'de, A: MapAccess<'de>, const UNIQUE: bool>(
    mut map: A,
    first: Cow<'de, str>,
) -> Result<(), A::Error> {
    let mut keys = BTreeSet::new();
    if UNIQUE {
        keys.insert(first);
    }
    map.next_value::<Syntax<UNIQUE>>()?;
    while let Some((ObjectKey(key), _)) = map.next_entry::<ObjectKey<'_>, Syntax<UNIQUE>>()? {
        check_unique::<A::Error, UNIQUE>(&mut keys, key)?;
    }
    Ok(())
}

fn check_unique<'de, E: Error, const UNIQUE: bool>(
    keys: &mut BTreeSet<Cow<'de, str>>,
    key: Cow<'de, str>,
) -> Result<(), E> {
    if UNIQUE && !keys.insert(key) {
        return Err(E::custom("duplicate JSON object key"));
    }
    Ok(())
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

    fn visit_string<E: Error>(self, key: String) -> Result<Self::Value, E> {
        checked_key(Cow::Owned(key))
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
    guard::decode_guarded::<T, false>(input)
}

/// Decode a closed request after rejecting duplicate keys at every depth.
pub fn decode_unique<'a, T: Deserialize<'a>>(input: &'a [u8]) -> serde_json::Result<T> {
    guard::decode_guarded::<T, true>(input)
}

/// Checks an arbitrary-precision number token before exact-number decoding.
pub fn finite_number<E: Error>(token: &str) -> Result<(), E> {
    if !token.parse::<f64>().is_ok_and(f64::is_finite) {
        return Err(E::custom("number out of range"));
    }
    Ok(())
}

pub struct StrCow<'de>(pub Cow<'de, str>);

impl<'de> Deserialize<'de> for StrCow<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_str(StrCowVisitor)
    }
}

struct StrCowVisitor;

impl<'de> Visitor<'de> for StrCowVisitor {
    type Value = StrCow<'de>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }
    fn visit_borrowed_str<E: Error>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(StrCow(Cow::Borrowed(v)))
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(StrCow(Cow::Owned(v.to_owned())))
    }
    fn visit_string<E: Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(StrCow(Cow::Owned(v)))
    }
}

pub(super) fn deserialize_cow<'de, S: serde::de::DeserializeSeed<'de>, E: Error>(
    seed: S,
    value: Cow<'de, str>,
) -> Result<S::Value, E> {
    use serde::de::value::{BorrowedStrDeserializer, StringDeserializer};
    match value {
        Cow::Borrowed(s) => seed.deserialize(BorrowedStrDeserializer::<E>::new(s)),
        Cow::Owned(s) => seed.deserialize(StringDeserializer::<E>::new(s)),
    }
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
            assert_eq!(
                super::decode::<serde_json::Value>(token.as_bytes()).is_ok(),
                accepted,
                "decode {token}"
            );
            assert_eq!(
                super::decode_unique::<serde_json::Value>(nested.as_bytes()).is_ok(),
                accepted,
                "decode_unique {nested}"
            );
        }
        assert_syntax(r#"{"same":1e400,"same":0}"#, false);
        assert_syntax(
            r#"{"1e400":"-1e400","value":"$serde_json::private::Number"}"#,
            true,
        );
    }

    #[test]
    fn single_pass_guarded_decode_checks_ignored_fields_and_uniqueness() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Small {
            ok: i64,
        }
        let clean = br#"{"ok":1,"ignored":{"nested":[1,2,3]}}"#;
        assert_eq!(super::decode::<Small>(clean).unwrap(), Small { ok: 1 });
        assert_eq!(
            super::decode_unique::<Small>(clean).unwrap(),
            Small { ok: 1 }
        );
        for bad in [
            br#"{"ok":1,"ignored":1e400}"#.as_slice(),
            br#"{"ok":1,"ignored":{"$serde_json::private::Number":"1"}}"#.as_slice(),
            br#"{"ok":1,"\u0024serde_json::private::RawValue":"1"}"#.as_slice(),
            br#"{"$serde_json::private::Number":"1","ok":1}"#.as_slice(),
        ] {
            assert!(
                super::decode::<Small>(bad).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        assert!(super::decode_unique::<Small>(br#"{"ok":1,"dup":1,"dup":2}"#).is_err());
        assert!(super::decode_unique::<serde_json::Value>(br#"{"a":1,"a":2}"#).is_err());
    }

    fn assert_syntax(input: &str, accepted: bool) {
        assert_eq!(
            serde_json::from_str::<JsonSyntax>(input).is_ok(),
            accepted,
            "{input}"
        );
    }

    #[test]
    fn unique_json_syntax_rejects_duplicate_and_escaped_keys() {
        use super::UniqueJsonSyntax;
        assert!(serde_json::from_str::<UniqueJsonSyntax>(r#"{"a":1,"b":{"c":2}}"#).is_ok());
        for dup in [
            r#"{"a":1,"a":2}"#,
            r#"{"a":1,"\u0061":2}"#,
            r#"{"nested":[{"x":1,"x":2}]}"#,
            r#"{"$serde_json::private::Number":"1"}"#,
            r#"{"n":1e400}"#,
        ] {
            assert!(
                serde_json::from_str::<UniqueJsonSyntax>(dup).is_err(),
                "{dup}"
            );
        }
    }
}
