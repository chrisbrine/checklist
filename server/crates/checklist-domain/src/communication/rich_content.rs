use crate::identity::InvalidIdentity;
use checklist_wire::json_input::canonicalize_json;
use serde_json::value::RawValue;

mod number;

/// Canonicalize the companion in a single pass without losing original numeric tokens.
/// The command decoder checks unique keys before calling this function.
pub fn canonical_content(value: &RawValue) -> Result<String, InvalidIdentity> {
    canonicalize_json(value.get(), number::canonical).ok_or(InvalidIdentity)
}

#[cfg(test)]
mod tests {
    use super::canonical_content;
    use serde_json::value::RawValue;

    #[test]
    fn single_pass_canonical_content_preserves_exact_numbers_escapes_and_ordering() {
        let raw = RawValue::from_string(
            r#"{ "z": [1.2300e+03, 18446744073709551616, -0.0, true, false, null, "\u0061\"b"], "a": { "\u0062": 2, "a": 1 } }"#.into(),
        )
        .unwrap();
        let out = canonical_content(&raw).unwrap();
        assert_eq!(
            out,
            r#"{"a":{"a":1,"b":2},"z":[1230,18446744073709551616,-0,true,false,null,"a\"b"]}"#
        );
        let distinct = RawValue::from_string(r#"{"x":18446744073709551617}"#.into()).unwrap();
        let base = RawValue::from_string(r#"{"x":18446744073709551616}"#.into()).unwrap();
        assert_ne!(
            canonical_content(&base).unwrap(),
            canonical_content(&distinct).unwrap()
        );
    }
}
