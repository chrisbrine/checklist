use super::{Map, RawValue, Result, Value, limits, number, parse, source_number};

pub(super) fn read(raw: &str, sealed: bool) -> Result<Value> {
    let mut input = raw.trim_start_matches(is_space);
    let value = read_value(&mut input, limits::get("json_nesting"), sealed)?;
    if !input.is_empty() {
        return Err("trailing JSON input");
    }
    Ok(value)
}

fn is_space(char: char) -> bool {
    matches!(char, ' ' | '\t' | '\n' | '\r')
}

fn take(input: &mut &str, expected: char) -> bool {
    if let Some(tail) = input.strip_prefix(expected) {
        *input = tail.trim_start_matches(is_space);
        return true;
    }
    false
}

fn read_value(input: &mut &str, depth: usize, sealed: bool) -> Result<Value> {
    if depth == 0 {
        return Err("move JSON exceeds its nesting bound");
    }
    if take(input, '{') {
        return Ok(Value::Object(read_object(input, depth - 1, sealed)?));
    }
    if take(input, '[') {
        return Ok(Value::Array(read_array(input, depth - 1, sealed)?));
    }
    let token = raw_scalar(input)?;
    if token.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
        return if sealed {
            number(token)
        } else {
            Ok(source_number(token))
        };
    }
    let scalar = parse(token)?;
    if matches!(&scalar, Value::String(text) if text.contains('\0')) {
        return Err("U+0000 in JSON string");
    }
    Ok(scalar)
}

fn raw_scalar<'a>(input: &mut &'a str) -> Result<&'a str> {
    let mut stream = serde_json::Deserializer::from_str(input).into_iter::<&RawValue>();
    let token = stream
        .next()
        .ok_or("missing JSON value")?
        .map_err(|_| "move row JSON")?;
    *input = input[stream.byte_offset()..].trim_start_matches(is_space);
    Ok(token.get())
}

fn read_object(input: &mut &str, depth: usize, sealed: bool) -> Result<Map<String, Value>> {
    let mut fields = Map::new();
    if take(input, '}') {
        return Ok(fields);
    }
    loop {
        if !input.starts_with('"') {
            return Err("expected JSON member name");
        }
        let key = parse::<String>(raw_scalar(input)?)?;
        if key.contains('\0') || !take(input, ':') {
            return Err("invalid JSON member name or separator");
        }
        let value = read_value(input, depth, sealed)?;
        if fields.insert(key, value).is_some() {
            return Err("duplicate JSON object key");
        }
        if take(input, '}') {
            return Ok(fields);
        }
        if !take(input, ',') {
            return Err("expected JSON member separator");
        }
    }
}

fn read_array(input: &mut &str, depth: usize, sealed: bool) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    if take(input, ']') {
        return Ok(items);
    }
    loop {
        items.push(read_value(input, depth, sealed)?);
        if take(input, ']') {
            return Ok(items);
        }
        if !take(input, ',') {
            return Err("expected JSON array separator");
        }
    }
}
