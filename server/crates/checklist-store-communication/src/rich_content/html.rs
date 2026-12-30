// Static allowlist matching the native rich-content parser. No source is executed.
use checklist_domain::communication::rich_content_css as css;
use std::collections::BTreeSet;

const ELEMENTS: &str = "section div span p h1 h2 h3 h4 h5 h6 ul ol li blockquote pre code strong em b i u s br hr figure figcaption table caption thead tbody tfoot tr th td a";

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

fn parse_children(markup: &mut Markup<'_>, closing: Option<&str>, depth: usize) -> Checked<()> {
    if depth > 32 {
        return Err("nesting deeper than 32 levels");
    }
    let mut has_text = false;
    while let Some(c) = markup.next() {
        if markup.child(c, closing, depth, &mut has_text)? {
            return Ok(());
        }
    }
    if closing.is_some() {
        return Err("element must have a closing tag");
    }
    Ok(())
}

fn parse_child(
    markup: &mut Markup<'_>,
    c: char,
    closing: Option<&str>,
    depth: usize,
    has_text: &mut bool,
) -> Checked<bool> {
    match c {
        '<' => {
            *has_text = false;
            return markup.element(closing, depth);
        }
        '&' => {
            markup.entity()?;
            *has_text = true;
        }
        _ => {
            if !*has_text {
                markup.bump()?;
                *has_text = true;
            }
        }
    }
    Ok(false)
}

fn parse_element(markup: &mut Markup<'_>, closing: Option<&str>, depth: usize) -> Checked<bool> {
    if markup.rest.starts_with(['!', '?']) {
        return Err("comments, declarations and processing instructions are not permitted");
    }
    if markup.take('/') {
        let name = markup.name();
        markup.skip_space();
        if !markup.take('>') || closing != Some(name.as_str()) {
            return Err("malformed or unexpected closing tag");
        }
        return Ok(true);
    }
    let tag = markup.name();
    if !ELEMENTS.split(' ').any(|e| e == tag) {
        return Err("element is not permitted");
    }
    let self_closing = markup.attributes(&tag)?;
    markup.bump()?;
    if !matches!(tag.as_str(), "br" | "hr") {
        if self_closing {
            return Err("element must have a closing tag");
        }
        markup.children(Some(&tag), depth + 1)?;
    }
    Ok(false)
}

fn parse_attributes(markup: &mut Markup<'_>, tag: &str) -> Checked<bool> {
    let mut seen = BTreeSet::new();
    loop {
        markup.skip_space();
        if markup.take('>') {
            return Ok(false);
        }
        if markup.take('/') {
            return markup.slash_end();
        }
        let name = markup.name();
        if name.is_empty() || seen.contains(&name) {
            return Err("malformed or duplicate attribute");
        }
        markup.skip_space();
        let value = if markup.take('=') {
            markup.skip_space();
            markup.quoted()?
        } else {
            String::new()
        };
        check_attribute(tag, &name, &value)?;
        seen.insert(name);
    }
}

fn parse_quoted(markup: &mut Markup<'_>) -> Checked<String> {
    let quote = markup
        .next()
        .filter(|ch| matches!(ch, '"' | '\''))
        .ok_or("attribute values must be quoted")?;
    let mut value = String::new();
    while let Some(c) = markup.next() {
        if c == quote {
            return Ok(value);
        }
        value.push(match c {
            '<' => return Err("< inside an attribute value"),
            '&' => markup.entity()?,
            _ => c,
        });
    }
    Err("unterminated attribute value")
}

impl Markup<'_> {
    fn children(&mut self, closing: Option<&str>, depth: usize) -> Checked<()> {
        parse_children(self, closing, depth)
    }

    fn child(
        &mut self,
        c: char,
        closing: Option<&str>,
        depth: usize,
        has_text: &mut bool,
    ) -> Checked<bool> {
        parse_child(self, c, closing, depth, has_text)
    }

    fn element(&mut self, closing: Option<&str>, depth: usize) -> Checked<bool> {
        parse_element(self, closing, depth)
    }

    fn bump(&mut self) -> Checked<()> {
        self.nodes += 1;
        if self.nodes > 2_000 {
            return Err("more than 2,000 parsed nodes");
        }
        Ok(())
    }

    fn attributes(&mut self, tag: &str) -> Checked<bool> {
        parse_attributes(self, tag)
    }

    fn slash_end(&mut self) -> Checked<bool> {
        if self.take('>') {
            Ok(true)
        } else {
            Err("malformed tag")
        }
    }

    fn quoted(&mut self) -> Checked<String> {
        parse_quoted(self)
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
    let elements: Vec<_> = ELEMENTS.split(' ').collect();
    css::validate(text, &elements, identifier)
}
