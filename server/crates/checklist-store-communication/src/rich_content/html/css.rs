use super::*;
const BORDER: &[&str] = &["none", "solid", "dashed", "dotted", "double"];
pub(super) fn validate(text: &str) -> Checked<usize> {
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
        rule_body(selectors, body)?;
    }
    Ok(rules)
}

fn rule_body(selectors: &str, body: &str) -> Checked<()> {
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
    Ok(())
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
    if value.len() > 200 {
        return false;
    }
    let words: Vec<_> = value.split(' ').filter(|v| !v.is_empty()).collect();
    let Some(&first) = words.first() else {
        return false;
    };
    let length = |word: &&str| css_length(word, false);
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
        _ => css_keyword(property, &words, first),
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

fn css_keyword(property: &str, words: &[&str], first: &str) -> bool {
    let one_of = |choices: &[&str]| words.len() == 1 && choices.contains(&first);
    match property {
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
