use super::scan::{Token, adjacent, at, next_group, previous};
use super::{Body, Declaration, Kind, function};

pub(super) fn line_counts(code: &str) -> Vec<usize> {
    let mut counts = vec![0];
    for line in code.lines() {
        counts.push(counts[counts.len() - 1] + usize::from(!line.trim().is_empty()));
    }
    counts
}

pub(super) fn measurements(
    declaration: &Declaration,
    tokens: &[Token<'_>],
    lines: &[usize],
) -> Vec<(&'static str, usize, usize)> {
    if declaration.kind == Kind::Type {
        let length = declaration.body.map_or(0, |body| {
            lines[tokens[body.close].line - 1].saturating_sub(lines[tokens[body.open].line])
        });
        return vec![
            ("swift-type-body-lines", length, 250),
            ("swift-type-nesting", declaration.depth, 1),
        ];
    }
    let (length, (nesting, cognitive, cyclomatic)) =
        declaration.body.map_or_else(Default::default, |body| {
            let length = lines[tokens[body.close].line] - lines[declaration.line - 1];
            (length, body_metrics(tokens, body))
        });
    vec![
        ("swift-function-lines", length, 50),
        ("swift-arguments", declaration.arguments, 5),
        ("swift-nesting", nesting, 3),
        ("swift-complexity", cognitive, 15),
        ("swift-cyclomatic-complexity", cyclomatic, 10),
        ("swift-function-nesting", declaration.depth, 2),
    ]
}

fn body_metrics(tokens: &[Token<'_>], body: Body) -> (usize, usize, usize) {
    let mut depth = 0;
    let mut max_depth = 0;
    let mut cognitive = 0;
    let mut cyclomatic = 0;
    let mut fallthroughs = 0;
    let mut index = body.open + 1;
    while index < body.close {
        match tokens[index].text {
            "{" if tokens[index].pair.is_some() => {
                depth += 1;
                max_depth = max_depth.max(depth);
            }
            "}" if tokens[index].pair.is_some() => depth -= 1,
            "func" => {
                index = function(tokens, index)
                    .and_then(|declaration| declaration.body)
                    .map_or(index, |inner| inner.close)
            }
            "#" if matches!(at(tokens, index + 1), "if" | "elseif" | "else" | "endif") => {
                index = directive_end(tokens, index, body.close);
            }
            "fallthrough" if previous(tokens, index) != "." => fallthroughs += 1,
            _ if is_branch(tokens, index) => {
                cognitive += 1;
                cyclomatic += usize::from(!matches!(tokens[index].text, "&&" | "||" | "?"));
            }
            _ => {}
        }
        index += 1;
    }
    (
        max_depth,
        cognitive,
        cyclomatic.saturating_sub(fallthroughs),
    )
}

fn directive_end(tokens: &[Token<'_>], mut index: usize, end: usize) -> usize {
    let line = tokens[index].line;
    while index + 1 < end && tokens[index + 1].line == line {
        index += 1;
    }
    index
}

fn is_branch(tokens: &[Token<'_>], index: usize) -> bool {
    if matches!(previous(tokens, index), "." | "#") {
        return false;
    }
    match tokens[index].text {
        "if" | "guard" | "for" | "repeat" | "catch" | "&&" | "||" => true,
        "while" => !after_repeat(tokens, index),
        "case" | "default" => case_label(tokens, index),
        "?" => {
            !adjacent(&tokens[index - 1], &tokens[index])
                && !adjacent(&tokens[index], &tokens[index + 1])
        }
        _ => false,
    }
}

fn after_repeat(tokens: &[Token<'_>], index: usize) -> bool {
    previous(tokens, index) == "}"
        && tokens[index - 1]
            .pair
            .is_some_and(|open| previous(tokens, open) == "repeat")
}

fn case_label(tokens: &[Token<'_>], index: usize) -> bool {
    if matches!(
        previous(tokens, index),
        "if" | "guard" | "for" | "while" | ","
    ) {
        return false;
    }
    let mut cursor = index + 1;
    while cursor < tokens.len() {
        match tokens[cursor].text {
            ":" => return true,
            "{" | "}" | ";" | "=" | "#" | "case" | "default" | "func" | "var" => break,
            _ => cursor = next_group(tokens, cursor),
        }
    }
    false
}
