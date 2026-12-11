/// Match Foundation's JSON number classes using the original token. Integers
/// keep their signed or unsigned value. A mantissa with more than 17 digits
/// (ignoring the zero before the decimal point) uses Foundation's decimal path.
pub(super) fn canonical(raw: &str) -> Option<String> {
    let (mantissa, exponent) = raw
        .split_once(['e', 'E'])
        .map_or((raw, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let unsigned = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let integer = exponent.is_none() && fraction.is_empty();
    if integer {
        if let Ok(value) = raw.parse::<i64>() {
            return Some(value.to_string());
        }
        if let Ok(value) = raw.parse::<u64>() {
            return Some(value.to_string());
        }
    }
    if integer || whole.trim_start_matches('0').len() + fraction.len() > 17 {
        let exponent = exponent.map_or(Some(0), |digits| digits.parse::<i32>().ok())?;
        return decimal(raw.starts_with('-'), whole, fraction, exponent);
    }

    let value = raw.parse::<f64>().ok().filter(|value| value.is_finite())?;
    Some(binary64(value))
}

fn decimal(negative: bool, whole: &str, fraction: &str, exponent: i32) -> Option<String> {
    // Foundation caps the written exponent at twice the maximum stored scale.
    if exponent.unsigned_abs() > 254 {
        return None;
    }
    // Foundation fills its 128-bit coefficient before applying the exponent.
    // Dropped whole digits raise the scale. Only retained fractional digits
    // lower it. Refuse discarded nonzero digits to preserve the exact value.
    let digits = [whole, fraction].concat();
    let mut coefficient = 0u128;
    let mut retained = 0;
    for digit in digits.bytes() {
        let Some(next) = coefficient
            .checked_mul(10)
            .and_then(|value| value.checked_add(u128::from(digit - b'0')))
        else {
            break;
        };
        coefficient = next;
        retained += 1;
    }
    if digits[retained..].bytes().any(|digit| digit != b'0') {
        return None;
    }
    let scale = i32::try_from(whole.len()).ok()? - i32::try_from(retained).ok()?;
    i8::try_from(scale).ok()?;
    let scale = i8::try_from(scale + exponent).ok()?;

    format_decimal(negative, &digits[..retained], scale)
}

fn format_decimal(negative: bool, digits: &str, scale: i8) -> Option<String> {
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some("0".into());
    }
    let dot = i32::try_from(digits.len()).ok()? + i32::from(scale);
    let digits = digits.trim_end_matches('0');
    let mut result = String::new();
    if negative {
        result.push('-');
    }
    if dot <= 0 {
        result.push_str("0.");
        result.extend(std::iter::repeat_n('0', usize::try_from(-dot).ok()?));
        result.push_str(digits);
    } else {
        let dot = usize::try_from(dot).ok()?;
        if dot < digits.len() {
            result.push_str(&digits[..dot]);
            result.push('.');
            result.push_str(&digits[dot..]);
        } else {
            result.push_str(digits);
            result.extend(std::iter::repeat_n('0', dot - digits.len()));
        }
    }
    Some(result)
}

// Foundation writes doubles with 17 significant digits, using %g's thresholds
// and two-digit exponents.
fn binary64(value: f64) -> String {
    let scientific = format!("{value:.16e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("scientific notation includes e");
    let exponent: i32 = exponent.parse().expect("formatted exponent is an integer");
    if !(-4..17).contains(&exponent) {
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        return format!("{mantissa}e{exponent:+03}");
    }
    let fractional_places = usize::try_from(16 - exponent).expect("bounded exponent");
    let fixed = format!("{value:.fractional_places$}");
    if fractional_places == 0 {
        return fixed;
    }
    fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
}
