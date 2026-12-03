use std::iter::Peekable;
use std::str::CharIndices;

pub(super) struct Token<'a> {
    pub text: &'a str,
    pub line: usize,
    pub pair: Option<usize>,
    offset: usize,
}

pub(super) fn tokens(code: &str) -> Vec<Token<'_>> {
    let mut chars = code.char_indices().peekable();
    let mut tokens = Vec::new();
    let mut line = 1;
    let mut groups = Vec::new();

    while let Some((start, character)) = chars.next() {
        line += usize::from(character == '\n');
        if character.is_whitespace() {
            continue;
        }
        let end = token_end(code, &mut chars, character);
        let index = tokens.len();
        tokens.push(Token {
            text: &code[start..end],
            line,
            pair: None,
            offset: start,
        });
        pair_group(&mut tokens, &mut groups, index);
    }
    tokens
}

fn token_end(code: &str, chars: &mut Peekable<CharIndices<'_>>, first: char) -> usize {
    if first == '`' {
        while let Some(&(_, next)) = chars.peek() {
            if next == '\n' {
                break;
            }
            chars.next();
            if next == '`' {
                break;
            }
        }
    } else if word(first) {
        while chars.next_if(|&(_, next)| word(next)).is_some() {}
    } else if let Some(&(_, next)) = chars.peek()
        && matches!(
            (first, next),
            ('&', '&') | ('|', '|') | ('?', '?') | ('-', '>')
        )
    {
        chars.next();
    }
    chars.peek().map_or(code.len(), |&(offset, _)| offset)
}

fn word(character: char) -> bool {
    character.is_alphanumeric()
        || matches!(character, '_' | '$')
        || ('\u{0300}'..='\u{036f}').contains(&character)
}

fn pair_group(tokens: &mut [Token<'_>], groups: &mut Vec<usize>, index: usize) {
    let closing = match tokens[index].text {
        "(" | "[" | "{" => {
            groups.push(index);
            return;
        }
        ")" => "(",
        "]" => "[",
        "}" => "{",
        _ => return,
    };
    let Some(&open) = groups.last() else {
        return;
    };
    if tokens[open].text == closing {
        tokens[open].pair = Some(index);
        tokens[index].pair = Some(open);
        groups.pop();
    }
}

pub(super) fn identifier(text: &str) -> bool {
    text.starts_with('`')
        || text
            .chars()
            .next()
            .is_some_and(|first| first.is_alphabetic() || first == '_')
}

pub(super) fn at<'a>(tokens: &[Token<'a>], index: usize) -> &'a str {
    tokens.get(index).map_or("", |token| token.text)
}

pub(super) fn previous<'a>(tokens: &[Token<'a>], index: usize) -> &'a str {
    index.checked_sub(1).map_or("", |index| at(tokens, index))
}

pub(super) fn joined(tokens: &[Token<'_>]) -> String {
    tokens.iter().map(|token| token.text).collect()
}

pub(super) fn adjacent(left: &Token<'_>, right: &Token<'_>) -> bool {
    left.offset + left.text.len() == right.offset
}

pub(super) fn next_group(tokens: &[Token<'_>], index: usize) -> usize {
    match tokens[index].pair {
        Some(end) if end > index => end + 1,
        _ => index + 1,
    }
}

pub(super) fn angle_end(tokens: &[Token<'_>], mut index: usize, end: usize) -> Option<usize> {
    let mut count = 1;
    index += 1;
    while index < end {
        match tokens[index].text {
            "<" => count += 1,
            ">" => {
                count -= 1;
                if count == 0 {
                    return Some(index);
                }
            }
            "=" | ")" | "]" | "{" | "}" | ";" => return None,
            _ => {}
        }
        index = next_group(tokens, index);
    }
    None
}

pub(super) fn header_body(tokens: &[Token<'_>], mut index: usize) -> Option<usize> {
    while index < tokens.len() {
        match tokens[index].text {
            "{" => return tokens[index].pair.map(|_| index),
            "}" | ";" | "#" | "func" | "init" | "deinit" | "subscript" | "var" | "let"
            | "struct" | "enum" | "protocol" | "extension" | "actor" | "import" | "typealias"
            | "associatedtype" | "return" | "if" | "guard" | "for" | "while" | "switch" | "get"
            | "set" | "willSet" | "didSet" => return None,
            _ => index = next_group(tokens, index),
        }
    }
    None
}

pub(super) fn parameters(tokens: &[Token<'_>], open: usize, close: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = open + 1;
    let mut index = start;
    let mut colon = None;
    let mut default = None;
    while index < close {
        match tokens[index].text {
            "," => {
                push_parameter(tokens, &mut parts, start, index, colon, default);
                start = index + 1;
                colon = None;
                default = None;
            }
            ":" if colon.is_none() => colon = Some(index),
            "=" if default.is_none() => default = Some(index),
            "<" => {
                if let Some(end) = generic_parameter_end(tokens, index, close, default.is_some()) {
                    index = end;
                }
            }
            _ => {}
        }
        index = next_group(tokens, index);
    }
    push_parameter(tokens, &mut parts, start, close, colon, default);
    parts
}

fn generic_parameter_end(
    tokens: &[Token<'_>],
    index: usize,
    close: usize,
    in_default: bool,
) -> Option<usize> {
    if in_default && !adjacent(&tokens[index - 1], &tokens[index]) {
        return None;
    }
    let end = angle_end(tokens, index, close)?;
    (!in_default || matches!(at(tokens, end + 1), "(" | "." | "?" | "[")).then_some(end)
}

fn push_parameter(
    tokens: &[Token<'_>],
    parts: &mut Vec<String>,
    start: usize,
    end: usize,
    colon: Option<usize>,
    default: Option<usize>,
) {
    if start == end {
        return;
    }
    let value_end = default.unwrap_or(end);
    let part = match colon {
        Some(colon) if colon < value_end => {
            let label = tokens[start..colon]
                .iter()
                .filter(|token| identifier(token.text))
                .collect::<Vec<_>>();
            let external = label
                .get(label.len().saturating_sub(2))
                .map_or("_", |token| token.text);
            format!("{external}:{}", joined(&tokens[colon + 1..value_end]))
        }
        _ => joined(&tokens[start..value_end]),
    };
    parts.push(part);
}
