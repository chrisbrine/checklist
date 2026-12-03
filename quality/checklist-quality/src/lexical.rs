mod swift_strings;

use crate::Finding;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Language {
    Rust,
    Swift,
    Sql,
}

pub(crate) struct Lexed {
    pub(crate) code: String,
    pub(crate) normalized: Vec<(usize, String)>,
    comments: Vec<(usize, String)>,
}

pub(crate) fn scan(source: &str, language: Language) -> Lexed {
    let mut scanner = Scanner::new(source, language);
    while scanner.index < scanner.input.len() {
        scanner.step();
    }
    scanner.finish()
}

struct Scanner<'a> {
    input: &'a [u8],
    language: Language,
    index: usize,
    line: usize,
    code: Vec<u8>,
    clean: Vec<u8>,
    comments: Vec<(usize, String)>,
    gap: bool,
}

impl<'a> Scanner<'a> {
    fn new(source: &'a str, language: Language) -> Self {
        Self {
            input: source.as_bytes(),
            language,
            index: 0,
            line: 1,
            code: source.as_bytes().to_vec(),
            clean: Vec::with_capacity(source.len()),
            comments: Vec::new(),
            gap: false,
        }
    }

    fn step(&mut self) {
        let index = self.index;
        if let Some((end, doc, width)) = self.comment() {
            self.mask_comment(index, end, doc, width);
            self.index = end;
        } else if let Some(end) = literal_end(self.input, index, self.language) {
            blank(&mut self.code[index..end]);
            if self.language == Language::Swift {
                swift_strings::preserve(&mut self.code[index..end], &self.input[index..end]);
            }
            self.gap = false;
            self.clean.extend_from_slice(&self.input[index..end]);
            self.line += self.input[index..end]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count();
            self.index = end;
        } else {
            let byte = self.input[index];
            self.push_clean(byte);
            self.line += usize::from(byte == b'\n');
            self.index += 1;
        }
    }

    fn push_clean(&mut self, byte: u8) {
        if byte.is_ascii_whitespace() && byte != b'\n' {
            self.gap = true;
            return;
        }
        if self.gap
            && self
                .clean
                .last()
                .is_some_and(|&last| tokens_attach(last, byte))
        {
            self.clean.push(b' ');
        }
        self.gap = false;
        self.clean.push(byte);
    }

    fn mask_comment(&mut self, start: usize, end: usize, doc: bool, width: usize) {
        let text = &self.input[start..end];
        if !doc {
            let tail = usize::from(text.starts_with(b"/*") && text.ends_with(b"*/")) * 2;
            let body = &text[width..text.len() - tail];
            self.comments
                .push((self.line, String::from_utf8_lossy(body).into_owned()));
        }
        blank(&mut self.code[start..end]);
        let newlines = text.iter().filter(|&&byte| byte == b'\n');
        self.line += newlines.clone().count();
        self.clean.extend(newlines);
        self.gap = true;
    }

    fn comment(&self) -> Option<(usize, bool, usize)> {
        let tail = &self.input[self.index..];
        let line_mark = if self.language == Language::Sql {
            b"--"
        } else {
            b"//"
        };
        if tail.starts_with(line_mark) {
            let end = tail
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(tail.len());
            let doc = self.language != Language::Sql
                && (tail.starts_with(b"///") || tail.starts_with(b"//!"));
            return Some((self.index + end, doc, 2));
        }
        tail.starts_with(b"/*").then(|| {
            let doc = self.language != Language::Sql
                && (tail.starts_with(b"/**") || tail.starts_with(b"/*!"));
            (self.index + block_end(tail), doc, 2)
        })
    }

    fn finish(self) -> Lexed {
        let clean = String::from_utf8(self.clean).expect("normalization preserves UTF-8");
        let normalized = clean
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.is_empty())
            .map(|(index, line)| (index + 1, line.to_owned()))
            .collect();
        Lexed {
            code: String::from_utf8(self.code).expect("masking preserves UTF-8"),
            normalized,
            comments: self.comments,
        }
    }
}

fn tokens_attach(left: u8, right: u8) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || !b.is_ascii() || b == b'_';
    word(left) && word(right)
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

fn block_end(tail: &[u8]) -> usize {
    let mut depth = 1;
    let mut index = 2;
    while index + 1 < tail.len() {
        match &tail[index..index + 2] {
            b"/*" => depth += 1,
            b"*/" => depth -= 1,
            _ => {
                index += 1;
                continue;
            }
        }
        index += 2;
        if depth == 0 {
            return index;
        }
    }
    tail.len()
}

fn literal_end(input: &[u8], index: usize, language: Language) -> Option<usize> {
    let tail = &input[index..];
    let length = match language {
        Language::Rust => rust_literal(tail),
        Language::Swift => swift_strings::end(tail),
        Language::Sql => sql_literal(tail),
    }?;
    Some(index + length)
}

fn rust_literal(tail: &[u8]) -> Option<usize> {
    for prefix in [b"br".as_slice(), b"cr", b"r"] {
        if let Some(after) = tail.strip_prefix(prefix) {
            let hashes = leading(after, b'#');
            if after.get(hashes) == Some(&b'"') {
                return Some(prefix.len() + quoted(after, hashes + 1, b"\"", hashes, false));
            }
        }
    }
    match tail[0] {
        b'"' => Some(quoted(tail, 1, b"\"", 0, true)),
        b'\'' => rust_character(tail),
        _ => None,
    }
}

fn rust_character(tail: &[u8]) -> Option<usize> {
    let content = &tail[1..];
    let width = match *content.first()? {
        0..=127 => 1,
        194..=223 => 2,
        224..=239 => 3,
        240..=244 => 4,
        _ => return None,
    };
    let first = std::str::from_utf8(content.get(..width)?)
        .ok()?
        .chars()
        .next()?;
    let end = if first == '\\' {
        quoted(tail, 1, b"'", 0, true)
    } else {
        2 + first.len_utf8()
    };
    (tail.get(end - 1) == Some(&b'\'') && !tail[..end].contains(&b'\n')).then_some(end)
}

fn sql_literal(tail: &[u8]) -> Option<usize> {
    match tail[0] {
        b'\'' | b'"' => Some(sql_quoted(tail, tail[0])),
        b'$' => sql_dollar(tail),
        _ => None,
    }
}

fn sql_quoted(tail: &[u8], delimiter: u8) -> usize {
    let mut index = 1;
    while let Some(byte) = tail.get(index) {
        if *byte == delimiter {
            if tail.get(index + 1) != Some(&delimiter) {
                return index + 1;
            }
            index += 1;
        }
        index += 1;
    }
    tail.len()
}

fn sql_dollar(tail: &[u8]) -> Option<usize> {
    let tag = 1 + tail[1..]
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
        .count();
    if tail.get(tag) != Some(&b'$') {
        return None;
    }
    let marker = &tail[..=tag];
    let content = &tail[tag + 1..];
    Some(
        content
            .windows(marker.len())
            .position(|window| window == marker)
            .map_or(tail.len(), |index| index + 2 * marker.len()),
    )
}

fn quoted(tail: &[u8], mut index: usize, marker: &[u8], hashes: usize, escapes: bool) -> usize {
    while index < tail.len() {
        let rest = &tail[index..];
        if escapes && rest[0] == b'\\' && leading(&rest[1..], b'#') >= hashes {
            index = (index + hashes + 2).min(tail.len());
            continue;
        }
        if rest.starts_with(marker) && leading(&rest[marker.len()..], b'#') >= hashes {
            return index + marker.len() + hashes;
        }
        index += 1;
    }
    tail.len()
}

fn leading(input: &[u8], byte: u8) -> usize {
    input.iter().take_while(|&&value| value == byte).count()
}

pub(crate) fn commented_findings(path: &str, lexed: &Lexed, language: Language) -> Vec<Finding> {
    let mut findings = std::collections::BTreeMap::new();
    for (line, comment) in &lexed.comments {
        let lines = comment.lines().enumerate().filter_map(|(offset, body)| {
            let body = body.trim().trim_start_matches('*').trim();
            looks_like_code(body, language).then_some((offset, body))
        });
        for (offset, body) in lines {
            let code: String = body.split_whitespace().collect();
            let subject = format!("{path}::{}", fingerprint([code.as_str()]));
            let finding = findings.entry(subject.clone()).or_insert_with(|| {
                Finding::new("commented-code", subject, 0, 0).at(path, line + offset)
            });
            finding.value += 1;
        }
    }
    findings.into_values().collect()
}

fn looks_like_code(line: &str, language: Language) -> bool {
    match language {
        Language::Rust => rust_commented(line),
        Language::Swift => swift_commented(line),
        Language::Sql => sql_commented(line),
    }
}

fn rust_commented(line: &str) -> bool {
    [
        "let ", "pub ", "fn ", "use ", "mod ", "impl ", "const ", "static ", "unsafe ", "match ",
        "if ", "for ",
    ]
    .iter()
    .any(|start| line.starts_with(start))
        && (line.ends_with(';') || line.ends_with('{'))
        || syn::parse_str::<syn::Stmt>(line).is_ok_and(|stmt| {
            matches!(
                stmt,
                syn::Stmt::Local(_) | syn::Stmt::Expr(_, Some(_)) | syn::Stmt::Macro(_)
            )
        })
}

fn swift_commented(line: &str) -> bool {
    [
        "let ", "var ", "func ", "self.", "guard ", "if ", "for ", "while ", "struct ", "class ",
        "enum ", "return ",
    ]
    .iter()
    .any(|start| line.starts_with(start))
        && line.contains(['=', '(', '{', ';'])
        || line.split_once('(').is_some_and(|(name, _)| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
                && line.ends_with(')')
        })
}

fn sql_commented(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    [
        "CREATE TABLE ",
        "ALTER TABLE ",
        "DROP TABLE ",
        "INSERT INTO ",
        "DELETE FROM ",
        "SELECT ",
        "UPDATE ",
    ]
    .iter()
    .any(|start| upper.starts_with(start))
        && (upper.ends_with([';', '(']) || upper.contains(" WHERE "))
}

pub(crate) fn fingerprint<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for line in lines {
        for byte in line.bytes().chain([0xff]) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::{Language, commented_findings, scan};

    #[test]
    fn normalizes_whitespace_and_comments_and_keeps_literal_contents() {
        let text =
            "  let x = r##\"/* content */\"##; // remove\n/* outer /* nested */ */\nlet y = 'é';";
        let result = scan(text, Language::Rust);
        assert_eq!(
            result.normalized,
            [
                (1, "let x=r##\"/* content */\"##;".into()),
                (3, "let y='é';".into())
            ]
        );
        assert!(!result.code.contains("content"));
        assert_eq!(result.code.lines().count(), 3);
    }

    #[test]
    fn recognizes_commented_source_but_leaves_prose_and_doc_comments() {
        let cases = [
            (
                Language::Rust,
                "// let value = receive();\n/// let value = receive();\n// try receiving the value",
            ),
            (
                Language::Swift,
                "// let value = receive()\n/// let value = receive()\n// Receive the value",
            ),
            (
                Language::Sql,
                "-- DELETE FROM tickets;\n-- Rows remain available to the operator",
            ),
        ];
        for (language, text) in cases {
            assert_eq!(
                commented_findings("sample", &scan(text, language), language).len(),
                1
            );
        }
    }

    #[test]
    fn retains_executable_interpolations_and_literal_lines_in_swift() {
        let text = r##"let x = #"a \#(ready ? fn("text") : 7) after"#"##;
        let swift = scan(text, Language::Swift);
        assert!(swift.code.contains("ready ? fn("));
        assert!(!swift.code.contains("after"));
        let literal = scan("let y = \"\"\"\nactual text\n\"\"\"", Language::Swift);
        assert!(!literal.code.lines().nth(1).unwrap().trim().is_empty());
    }

    #[test]
    fn handles_swift_raw_literals_and_sql_dollar_literals() {
        let swift = scan("let x = #\"// hidden\"#\nlet y = 2", Language::Swift);
        assert!(!swift.code.contains("hidden"));
        assert!(swift.code.contains("let y"));
        let sql = scan(
            "SELECT $tag$--hidden$tag$; -- prose\nSELECT 1;",
            Language::Sql,
        );
        assert!(!sql.code.contains("hidden"));
        assert_eq!(sql.normalized.len(), 2);
    }
}
