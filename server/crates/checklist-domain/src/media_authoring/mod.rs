//! Canonical media primitives shared by authoring and immutable review evidence.
pub mod canonical;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::digest::{SHA256, digest};
use std::fmt::Write;

pub const ROUND_STATES: &[&str] = &["draft", "open", "closed", "canceled", "archived"];
pub const MAX_ENABLED_TYPES: i64 = 8;
pub const MAX_INLINE_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_MEDIA_CURSOR_BYTES: usize = 1024;

pub fn decode_query_filter(wire: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(wire).ok()
}

pub fn canonical_query_filter(value: &impl serde::Serialize) -> Option<Vec<u8>> {
    serde_jcs::to_vec(value).ok()
}

pub fn sha256(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest(&SHA256, bytes).as_ref() {
        write!(hex, "{byte:02x}").expect("writing to a String");
    }
    hex
}

pub fn atom(output: &mut Vec<u8>, value: &str) {
    output.extend(value.len().to_string().bytes());
    output.push(b':');
    output.extend(value.bytes());
}

pub fn bit(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

// Swift uses POSIX %.17g on the same finite binary64 values.
pub fn number(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if value == 0.0 {
        return "0".into();
    }
    let scientific = format!("{:.16e}", value.abs());
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return scientific;
    };
    let mut output = if value.is_sign_negative() {
        String::from("-")
    } else {
        String::new()
    };
    if !(-4..17).contains(&exponent) {
        output.push_str(mantissa.trim_end_matches('0').trim_end_matches('.'));
        write!(
            output,
            "e{}{:02}",
            if exponent < 0 { '-' } else { '+' },
            exponent.abs()
        )
        .expect("writing to a String");
    } else {
        let decimal = format!("{:.*}", (16 - exponent) as usize, value.abs());
        output.push_str(if decimal.contains('.') {
            decimal.trim_end_matches('0').trim_end_matches('.')
        } else {
            &decimal
        });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn media_binary64_uses_posix_general_form() {
        for (input, expected) in [
            (-0.0, "0"),
            (0.1, "0.10000000000000001"),
            (1e-5, "1.0000000000000001e-05"),
            (1e-4, "0.0001"),
            (1e17, "1e+17"),
            (1e16, "10000000000000000"),
            (-12.125, "-12.125"),
        ] {
            assert_eq!(number(input), expected);
        }
        // Non-finite floats never panic.
        assert!(!number(f64::NAN).is_empty());
        assert!(!number(f64::INFINITY).is_empty());
        assert!(!super::canonical::canonical(&serde_json::json!({"n": 42, "f": -0.0})).is_empty());
    }
}
