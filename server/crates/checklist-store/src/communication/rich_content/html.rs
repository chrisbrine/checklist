// Static allowlist matching the native rich-content parser. No source is executed.
use std::collections::BTreeSet;

const ELEMENTS: &[&str] = &[
    "section",
    "div",
    "span",
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "blockquote",
    "pre",
    "code",
    "strong",
    "em",
    "b",
    "i",
    "u",
    "s",
    "br",
    "hr",
    "figure",
    "figcaption",
    "table",
    "caption",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "th",
    "td",
    "a",
];

type Checked<T> = Result<T, &'static str>;

pub(super) fn markup(text: &str) -> Checked<usize> {
    let mut parser = Markup {
        rest: text,
        nodes: 0,
    };
    parser.children(None, 0)?;
    Ok(parser.nodes)
}

struct Markup<'a> {
    rest: &'a str,
    nodes: usize,
}

impl Markup<'_> {
    fn children(&mut self, closing: Option<&str>, depth: usize) -> Checked<()> {
        if depth > 32 {
            return Err("nesting deeper than 32 levels");
        }
        let mut has_text = false;
        while let Some(c) = self.next() {
            match c {
                '<' => {
                    has_text = false;
                    if self.rest.starts_with(['!', '?']) {
                        return Err(
                            "comments, declarations and processing instructions are not permitted",
                        );
                    }
                    if self.take('/') {
                        let name = self.name();
                        self.skip_space();
                        if !self.take('>') || closing != Some(name.as_str()) {
                            return Err("malformed or unexpected closing tag");
                        }
                        return Ok(());
                    }
                    let tag = self.name();
                    if !ELEMENTS.contains(&tag.as_str()) {
                        return Err("element is not permitted");
                    }
                    let self_closing = self.attributes(&tag)?;
                    self.bump()?;
                    if !matches!(tag.as_str(), "br" | "hr") {
                        if self_closing {
                            return Err("element must have a closing tag");
                        }
                        self.children(Some(&tag), depth + 1)?;
                    }
                }
                '&' => {
                    self.entity()?;
                    has_text = true;
                }
                _ => {
                    if !has_text {
                        self.bump()?;
                        has_text = true;
                    }
                }
            }
        }
        if closing.is_some() {
            return Err("element must have a closing tag");
        }
        Ok(())
    }

    fn bump(&mut self) -> Checked<()> {
        self.nodes += 1;
        if self.nodes > 2_000 {
            return Err("more than 2,000 parsed nodes");
        }
        Ok(())
    }

    fn attributes(&mut self, tag: &str) -> Checked<bool> {
        let mut seen = BTreeSet::new();
        loop {
            self.skip_space();
            if self.take('>') {
                return Ok(false);
            }
            if self.take('/') {
                return if self.take('>') {
                    Ok(true)
                } else {
                    Err("malformed tag")
                };
            }
            let name = self.name();
            if name.is_empty() || seen.contains(&name) {
                return Err("malformed or duplicate attribute");
            }
            self.skip_space();
            let value = if self.take('=') {
                self.skip_space();
                self.quoted()?
            } else {
                String::new()
            };
            check_attribute(tag, &name, &value)?;
            seen.insert(name);
        }
    }

    fn quoted(&mut self) -> Checked<String> {
        let quote = self
            .next()
            .filter(|ch| matches!(ch, '"' | '\''))
            .ok_or("attribute values must be quoted")?;
        let mut value = String::new();
        while let Some(c) = self.next() {
            if c == quote {
                return Ok(value);
            }
            value.push(match c {
                '<' => return Err("< inside an attribute value"),
                '&' => self.entity()?,
                _ => c,
            });
        }
        Err("unterminated attribute value")
    }

    fn entity(&mut self) -> Checked<char> {
        let (name, tail) = self
            .rest
            .split_once(';')
            .ok_or("unterminated character reference")?;
        if name.chars().take(13).count() > 12 {
            return Err("unterminated character reference");
        }
        self.rest = tail;
        match name {
            "amp" => Ok('&'),
            "lt" => Ok('<'),
            "gt" => Ok('>'),
            "quot" => Ok('"'),
            "apos" => Ok('\''),
            "nbsp" => Ok('\u{00a0}'),
            _ => {
                let digits = name
                    .strip_prefix('#')
                    .ok_or("unsupported character reference")?;
                let (digits, radix) = digits
                    .strip_prefix(['x', 'X'])
                    .map_or((digits, 10), |hex| (hex, 16));
                u32::from_str_radix(digits, radix)
                    .ok()
                    .filter(|code| *code != 0)
                    .and_then(char::from_u32)
                    .ok_or("unsupported character reference")
            }
        }
    }

    fn take(&mut self, ch: char) -> bool {
        if let Some(rest) = self.rest.strip_prefix(ch) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn next(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn name(&mut self) -> String {
        let rest = self
            .rest
            .trim_start_matches(|c: char| c.is_alphanumeric() || c == '-');
        let name = self.rest[..self.rest.len() - rest.len()].to_lowercase();
        self.rest = rest;
        name
    }

    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start();
    }
}

fn check_attribute(tag: &str, name: &str, value: &str) -> Checked<()> {
    let valid = match name {
        "class" => value
            .split(' ')
            .filter(|word| !word.is_empty())
            .all(identifier),
        "lang" | "aria-label" => value.len() <= 200,
        "dir" => matches!(value, "ltr" | "rtl" | "auto"),
        "colspan" | "rowspan" => {
            matches!(tag, "td" | "th")
                && value
                    .parse::<u8>()
                    .is_ok_and(|number| (1..=20).contains(&number))
        }
        "href" => tag == "a" && https_link(value),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("attribute or value is not permitted")
    }
}

fn https_link(value: &str) -> bool {
    if value.len() > 4_096 || value.chars().any(char::is_control) {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map_or("", |(host, _)| host.trim_start_matches('['))
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    !host.is_empty() && !host.contains(|c: char| c.is_whitespace() || c == '\\')
}

fn identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && !value.as_bytes()[0].is_ascii_digit()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

pub(super) fn css(text: &str) -> Checked<usize> {
    let mut source = text.to_owned();
    while let Some(start) = source.find("/*") {
        let tail = start + 2;
        let end = source[tail..].find("*/").ok_or("unterminated comment")?;
        source.replace_range(start..tail + end + 2, "");
    }
    let lowered = source.to_lowercase();
    if [
        "@",
        "url(",
        "\\",
        "<",
        "expression",
        "var(",
        "calc(",
        "!important",
    ]
    .iter()
    .any(|term| lowered.contains(term))
    {
        return Err("CSS contains a forbidden construct");
    }

    let mut rules = 0;
    let mut rest = lowered.as_str();
    while !rest.trim().is_empty() {
        rules += 1;
        if rules > 128 {
            return Err("more than 128 CSS rules");
        }
        let (selectors, body) = rest.split_once('{').ok_or("malformed rule")?;
        let (body, tail) = body.split_once('}').ok_or("malformed rule")?;
        rest = tail;
        if body.contains('{') {
            return Err("nested blocks are not permitted");
        }
        let mut has_selector = false;
        for selector in selectors
            .trim()
            .split(',')
            .filter(|entry| !entry.is_empty())
        {
            has_selector = true;
            check_selector(selector)?;
        }
        if !has_selector {
            return Err("a rule needs a selector");
        }
        for declaration in body
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            let (property, value) = declaration.split_once(':').ok_or("malformed declaration")?;
            if !css_value(
                property.trim_matches(horizontal_space),
                value.trim_matches(horizontal_space),
            ) {
                return Err("CSS property or value is not permitted");
            }
        }
    }
    Ok(rules)
}

fn horizontal_space(c: char) -> bool {
    c.is_whitespace()
        && !matches!(
            c,
            '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{b}' | '\u{c}'
        )
}

fn check_selector(selector: &str) -> Checked<()> {
    let mut steps = 0;
    for step in selector
        .split([' ', '\n', '\t'])
        .filter(|step| !step.is_empty())
    {
        steps += 1;
        let (tag, class) = step
            .split_once('.')
            .map_or((step, None), |(tag, class)| (tag, Some(class)));
        if (!tag.is_empty() && !ELEMENTS.contains(&tag))
            || class.is_some_and(|class| !identifier(class))
            || (tag.is_empty() && class.is_none())
        {
            return Err("selector step is not permitted");
        }
    }
    if !(1..=4).contains(&steps) {
        return Err("selectors have 1–4 descendant steps");
    }
    Ok(())
}

fn css_value(property: &str, value: &str) -> bool {
    const BORDER: &[&str] = &["none", "solid", "dashed", "dotted", "double"];
    if value.len() > 200 {
        return false;
    }
    let words: Vec<_> = value.split(' ').filter(|v| !v.is_empty()).collect();
    let Some(&first) = words.first() else {
        return false;
    };
    let length = |word: &&str| css_length(word, false);
    let one_of = |choices: &[&str]| words.len() == 1 && choices.contains(&first);
    match property {
        "color" | "background-color" | "border-color" => words.len() == 1 && css_color(first),
        "line-height" => {
            words.len() == 1
                && first
                    .parse::<f64>()
                    .map_or_else(|_| css_length(first, false), |n| (0.0..=4.0).contains(&n))
        }
        "font-size" | "width" | "max-width" | "border-width" | "gap" => {
            words.len() <= 2 && words.iter().all(length)
        }
        "padding" | "margin" => words.len() <= 4 && words.iter().all(length),
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" | "margin-top"
        | "margin-right" | "margin-bottom" | "margin-left" => words.len() == 1 && length(&first),
        "border" => {
            words.len() <= 3
                && words
                    .iter()
                    .all(|v| length(v) || css_color(v) || BORDER.contains(v))
        }
        "grid-template-columns" => {
            let repeat = first
                .strip_prefix("repeat(")
                .and_then(|s| s.strip_suffix(",minmax(0,1fr))"));
            (words.len() == 1
                && repeat.is_some_and(|s| {
                    s.parse::<u8>()
                        .is_ok_and(|count| (1..=20).contains(&count) && count.to_string() == s)
                }))
                || (words.len() <= 20 && words.iter().all(|word| css_length(word, true)))
        }
        "font-weight" => one_of(&[
            "normal", "bold", "bolder", "lighter", "100", "200", "300", "400", "500", "600", "700",
            "800", "900",
        ]),
        "font-style" => one_of(&["normal", "italic"]),
        "text-align" => one_of(&["left", "right", "center", "start", "end", "justify"]),
        "text-decoration" => one_of(&["none", "underline", "line-through"]),
        "white-space" => one_of(&["normal", "nowrap", "pre", "pre-wrap", "pre-line"]),
        "overflow-wrap" => one_of(&["normal", "anywhere", "break-word"]),
        "border-style" => one_of(BORDER),
        "display" => one_of(&["block", "inline", "inline-block", "flex", "grid", "none"]),
        "flex-direction" => one_of(&["row", "column", "row-reverse", "column-reverse"]),
        "flex-wrap" => one_of(&["nowrap", "wrap"]),
        "align-items" => one_of(&[
            "start",
            "end",
            "center",
            "stretch",
            "baseline",
            "flex-start",
            "flex-end",
        ]),
        "justify-content" => one_of(&[
            "start",
            "end",
            "center",
            "space-between",
            "space-around",
            "space-evenly",
            "flex-start",
            "flex-end",
        ]),
        _ => false,
    }
}

fn css_color(word: &str) -> bool {
    matches!(word, "transparent" | "currentcolor")
        || word.strip_prefix('#').is_some_and(|hex| {
            matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

fn css_length(word: &str, allow_fr: bool) -> bool {
    word == "0"
        || [("px", 4096.0), ("rem", 64.0), ("%", 100.0), ("fr", 64.0)]
            .into_iter()
            .any(|(unit, max)| {
                (unit != "fr" || allow_fr)
                    && word
                        .strip_suffix(unit)
                        .and_then(|n| n.parse::<f64>().ok())
                        .is_some_and(|n| (0.0..=max).contains(&n))
            })
}
