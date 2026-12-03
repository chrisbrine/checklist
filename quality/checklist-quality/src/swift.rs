mod scan;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use crate::Finding;
use scan::{
    Token, adjacent, angle_end, at, header_body, identifier, joined, next_group, parameters,
    previous, tokens,
};

const FUNCTION_LINES: usize = 60;
const ARGUMENTS: usize = 6;
const NESTING: usize = 4;
const COMPLEXITY: usize = 15;

#[derive(Clone, Copy)]
struct Body {
    open: usize,
    close: usize,
}

impl Body {
    fn at(tokens: &[Token<'_>], open: usize) -> Option<Self> {
        Some(Self {
            open,
            close: tokens[open].pair?,
        })
    }
}

struct Declaration {
    name: String,
    signature: Vec<String>,
    arguments: usize,
    line: usize,
    body: Option<Body>,
}

struct Scope {
    name: String,
    body: Body,
}

pub(crate) fn findings(path: &str, code: &str) -> Vec<Finding> {
    let tokens = tokens(code);
    let mut scopes = Vec::new();
    let mut declarations = Vec::new();
    collect_declarations(&tokens, &mut scopes, &mut declarations);
    let mut occurrences = HashMap::new();
    for declaration in &declarations {
        *occurrences.entry(declaration.name.as_str()).or_insert(0) += 1;
    }

    let mut counts = HashMap::new();
    let mut result = Vec::new();
    let line_counts = nonempty_line_counts(code);
    for declaration in &declarations {
        let mut name = declaration.name.clone();
        if occurrences[declaration.name.as_str()] > 1 {
            name.push_str(&format!("({})", declaration.signature.join(",")));
        }
        let occurrence = counts.entry(name.clone()).or_insert(0);
        *occurrence += 1;
        if *occurrence > 1 {
            name.push_str(&format!("#{occurrence}"));
        }
        let subject = format!("{path}::{name}");
        for (rule, value, limit) in measurements(declaration, &tokens, &line_counts) {
            if value > limit {
                result.push(
                    Finding::new(rule, subject.clone(), value, limit).at(path, declaration.line),
                );
            }
        }
    }
    result
}

fn collect_declarations(
    tokens: &[Token<'_>],
    scopes: &mut Vec<Scope>,
    declarations: &mut Vec<Declaration>,
) {
    for (index, token) in tokens.iter().enumerate() {
        while scopes.last().is_some_and(|scope| scope.body.close <= index) {
            scopes.pop();
        }
        match token.text {
            "class" | "struct" | "enum" | "actor" | "extension" | "protocol" => {
                if let Some(scope) = type_scope(tokens, index) {
                    scopes.push(scope);
                }
            }
            "func" | "init" | "deinit" | "subscript" => {
                if let Some(declaration) = function(tokens, index) {
                    add_function(tokens, scopes, declarations, declaration);
                }
            }
            "var" => {
                if let Some(scope) = collect_property(tokens, index, scopes, declarations) {
                    scopes.push(scope);
                }
            }
            _ => {}
        }
    }
}

fn type_scope(tokens: &[Token<'_>], index: usize) -> Option<Scope> {
    let name = at(tokens, index + 1);
    if !identifier(name)
        || matches!(name, "func" | "var" | "subscript" | "let")
        || matches!(previous(tokens, index), ":" | "&" | ".")
    {
        return None;
    }
    let mut end = index + 2;
    while at(tokens, end) == "." && identifier(at(tokens, end + 1)) {
        end += 2;
    }
    let body = Body::at(tokens, header_body(tokens, end)?)?;
    Some(Scope {
        name: joined(&tokens[index + 1..end]),
        body,
    })
}

fn function(tokens: &[Token<'_>], index: usize) -> Option<Declaration> {
    let kind = tokens[index].text;
    if previous(tokens, index) == "." {
        return None;
    }
    let mut name = kind.to_owned();
    let mut cursor = index + 1;
    if kind == "deinit" {
        return Some(Declaration {
            name,
            signature: Vec::new(),
            arguments: 0,
            line: tokens[index].line,
            body: header_body(tokens, cursor).and_then(|open| Body::at(tokens, open)),
        });
    }
    if kind == "func" {
        cursor = function_name_end(tokens, cursor)?;
        name = joined(&tokens[index + 1..cursor]);
    } else if kind == "init" && matches!(at(tokens, cursor), "?" | "!") {
        cursor += 1;
    }
    let generics = cursor;
    if at(tokens, cursor) == "<" {
        cursor = angle_end(tokens, cursor, tokens.len())? + 1;
    }
    if at(tokens, cursor) != "(" {
        return None;
    }
    let close = tokens[cursor].pair?;
    let mut signature = parameters(tokens, cursor, close);
    let arguments = signature.len();
    if generics != cursor {
        signature.push(joined(&tokens[generics..cursor]));
    }
    let body = header_body(tokens, close + 1).and_then(|open| Body::at(tokens, open));
    add_return_type(tokens, close, body, &mut signature);
    Some(Declaration {
        name,
        signature,
        arguments,
        line: tokens[index].line,
        body,
    })
}

fn function_name_end(tokens: &[Token<'_>], start: usize) -> Option<usize> {
    if identifier(at(tokens, start)) {
        return Some(start + 1);
    }
    let mut end = start;
    while let Some(token) = tokens.get(end) {
        if token.text == "(" {
            return (end > start).then_some(end);
        }
        if token.text == "<"
            && end > start
            && identifier(at(tokens, end + 1))
            && angle_end(tokens, end, tokens.len())
                .is_some_and(|close| at(tokens, close + 1) == "(")
        {
            return Some(end);
        }
        if token
            .text
            .contains(|character: char| character.is_alphanumeric() || character.is_whitespace())
            || matches!(token.text, "{" | "}" | ")" | "[" | "]" | ";" | ":" | ",")
        {
            break;
        }
        end += 1;
    }
    None
}

fn add_return_type(
    tokens: &[Token<'_>],
    close: usize,
    body: Option<Body>,
    signature: &mut Vec<String>,
) {
    let Some(body) = body else { return };
    let suffix = &tokens[close + 1..body.open];
    if !suffix.is_empty() {
        signature.push(joined(suffix));
    }
}

fn qualify(scopes: &[Scope], name: &str) -> String {
    scopes
        .iter()
        .map(|scope| scope.name.as_str())
        .chain([name])
        .collect::<Vec<_>>()
        .join(".")
}

fn add_function(
    tokens: &[Token<'_>],
    scopes: &mut Vec<Scope>,
    declarations: &mut Vec<Declaration>,
    mut declaration: Declaration,
) {
    let name = declaration.name;
    declaration.name = qualify(scopes, &name);
    let body = declaration.body;
    let signature = declaration.signature.clone();
    let subscript = name == "subscript";
    if subscript && body.is_some_and(|body| has_accessors(tokens, body)) {
        declaration.body = None;
    }
    declarations.push(declaration);
    if let Some(body) = body {
        if subscript && has_accessors(tokens, body) {
            let name = qualify(scopes, &name);
            collect_accessors(tokens, &name, body, &signature, declarations);
        }
        scopes.push(Scope { name, body });
    }
}

fn collect_property(
    tokens: &[Token<'_>],
    index: usize,
    scopes: &[Scope],
    declarations: &mut Vec<Declaration>,
) -> Option<Scope> {
    let name = at(tokens, index + 1);
    if !identifier(name) || !matches!(at(tokens, index + 2), ":" | "=") {
        return None;
    }
    let body = Body::at(tokens, header_body(tokens, index + 2)?)?;
    let qualified = qualify(scopes, name);
    let initialized = property_has_initializer(tokens, index + 2, body.open);
    if has_accessors(tokens, body) {
        collect_accessors(tokens, &qualified, body, &[], declarations);
    } else {
        if initialized {
            return None;
        }
        declarations.push(Declaration {
            name: format!("{qualified}.get"),
            signature: Vec::new(),
            arguments: 0,
            line: tokens[index].line,
            body: Some(body),
        });
    }
    Some(Scope {
        name: name.to_owned(),
        body,
    })
}

fn property_has_initializer(tokens: &[Token<'_>], mut cursor: usize, end: usize) -> bool {
    while cursor < end {
        if tokens[cursor].text == "=" {
            return true;
        }
        cursor = next_group(tokens, cursor);
    }
    false
}

fn has_accessors(tokens: &[Token<'_>], body: Body) -> bool {
    let cursor = accessor_start(tokens, body.open + 1);
    is_accessor(at(tokens, cursor))
        && (accessor_body(tokens, cursor, body.close).is_some()
            || matches!(
                at(tokens, cursor + 1),
                "}" | "get" | "set" | "async" | "throws"
            ))
}

fn accessor_start(tokens: &[Token<'_>], mut cursor: usize) -> usize {
    loop {
        match at(tokens, cursor) {
            "@" if identifier(at(tokens, cursor + 1)) => {
                cursor += 2;
                if at(tokens, cursor) == "(" {
                    cursor = next_group(tokens, cursor);
                }
            }
            "mutating" | "nonmutating" => cursor += 1,
            _ => return cursor,
        }
    }
}

fn is_accessor(token: &str) -> bool {
    matches!(
        token,
        "get" | "set" | "willSet" | "didSet" | "_read" | "_modify" | "read" | "modify"
    )
}

fn collect_accessors(
    tokens: &[Token<'_>],
    name: &str,
    group: Body,
    signature: &[String],
    declarations: &mut Vec<Declaration>,
) {
    let mut cursor = group.open + 1;
    while cursor < group.close {
        cursor = accessor_start(tokens, cursor);
        let accessor = tokens[cursor].text;
        if is_accessor(accessor)
            && let Some(body) = accessor_body(tokens, cursor, group.close)
        {
            declarations.push(Declaration {
                name: format!("{name}.{accessor}"),
                signature: signature.to_vec(),
                arguments: 0,
                line: tokens[cursor].line,
                body: Some(body),
            });
            cursor = body.close + 1;
            continue;
        }
        cursor = next_group(tokens, cursor);
    }
}

fn accessor_body(tokens: &[Token<'_>], index: usize, group_end: usize) -> Option<Body> {
    let mut cursor = index + 1;
    while matches!(at(tokens, cursor), "(" | "async" | "throws" | "rethrows") {
        cursor = next_group(tokens, cursor);
    }
    (cursor < group_end && at(tokens, cursor) == "{")
        .then(|| Body::at(tokens, cursor))
        .flatten()
}

fn nonempty_line_counts(code: &str) -> Vec<usize> {
    let mut counts = vec![0];
    let mut count = 0;
    for line in code.lines() {
        count += usize::from(!line.trim().is_empty());
        counts.push(count);
    }
    counts
}

fn measurements(
    declaration: &Declaration,
    tokens: &[Token<'_>],
    line_counts: &[usize],
) -> [(&'static str, usize, usize); 4] {
    let (lines, nesting, complexity) = declaration.body.map_or((0, 0, 0), |body| {
        let close = &tokens[body.close];
        let lines = line_counts[close.line] - line_counts[declaration.line - 1];
        let (nesting, complexity) = body_metrics(tokens, body);
        (lines, nesting, complexity)
    });
    [
        ("swift-function-lines", lines, FUNCTION_LINES),
        ("swift-arguments", declaration.arguments, ARGUMENTS),
        ("swift-nesting", nesting, NESTING),
        ("swift-complexity", complexity, COMPLEXITY),
    ]
}

fn body_metrics(tokens: &[Token<'_>], body: Body) -> (usize, usize) {
    let mut depth = 0;
    let mut max_depth = 0;
    let mut branches = 0;
    let mut index = body.open + 1;
    while index < body.close {
        match tokens[index].text {
            "{" if tokens[index].pair.is_some() => {
                depth += 1;
                max_depth = max_depth.max(depth);
            }
            "}" if tokens[index].pair.is_some() => depth -= 1,
            "func" => {
                if let Some(inner) =
                    function(tokens, index).and_then(|declaration| declaration.body)
                {
                    index = inner.close;
                }
            }
            "#" if matches!(at(tokens, index + 1), "if" | "elseif" | "else" | "endif") => {
                index = directive_end(tokens, index, body.close);
            }
            _ => branches += usize::from(is_branch(tokens, index)),
        }
        index += 1;
    }
    (max_depth, branches)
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
