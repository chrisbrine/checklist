use axum::http::Uri;

pub fn require_queryless<E>(uri: &Uri, error: E) -> Result<(), E> {
    if uri.query().is_some() {
        return Err(error);
    }
    Ok(())
}

pub fn path_matches(template: &str, raw_path: &str) -> bool {
    let mut raw = raw_path.split('/');
    for part in template.split('/') {
        let Some(value) = raw.next() else {
            return false;
        };
        if !segment_matches(part, value) {
            return false;
        }
    }
    raw.next().is_none()
}

fn segment_matches(template: &str, value: &str) -> bool {
    if template.starts_with('{') {
        encoded_segment(value.as_bytes())
    } else {
        template == value
    }
}

fn encoded_segment(raw: &[u8]) -> bool {
    // This is the published ingress segment grammar, in encoded characters.
    // A leading dot needs a path character immediately after it.
    let (leading_dot, raw) = match raw.strip_prefix(b".") {
        Some(tail) => (1, tail),
        None => (0, raw),
    };
    let Some(mut rest) = path_char(raw) else {
        return false;
    };
    for _ in 0..(511 - leading_dot) {
        rest = match rest {
            [] => return true,
            [b'.', tail @ ..] => tail,
            raw => match path_char(raw) {
                Some(tail) => tail,
                None => return false,
            },
        };
    }
    rest.is_empty()
}

fn path_char(raw: &[u8]) -> Option<&[u8]> {
    match raw {
        [b'%', b'2', b'0', tail @ ..]
        | [
            b'%',
            b'8'..=b'9' | b'A'..=b'F',
            b'0'..=b'9' | b'A'..=b'F',
            tail @ ..,
        ] => Some(tail),
        [head, tail @ ..] if head.is_ascii_alphanumeric() || b"_~!$&'()+,;=:@-".contains(head) => {
            Some(tail)
        }
        _ => None,
    }
}
