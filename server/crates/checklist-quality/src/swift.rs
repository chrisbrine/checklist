mod metrics;
pub(crate) mod scan;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use crate::Finding;
use metrics::{line_counts, measurements};
use scan::{
    Token, angle_end, at, header_body, identifier, joined, next_group, parameters, previous, tokens,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Type,
    Function,
    Callable,
}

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
    kind: Kind,
    depth: usize,
}

impl Declaration {
    fn key(&self) -> (bool, &str) {
        (self.kind == Kind::Type, &self.name)
    }

    fn accessor(name: String, signature: Vec<String>, line: usize, body: Option<Body>) -> Self {
        Self {
            name,
            signature,
            arguments: 0,
            line,
            body,
            kind: Kind::Callable,
            depth: 0,
        }
    }
}

struct Scope {
    name: String,
    body: Body,
    kind: Kind,
}

pub(crate) fn findings(path: &str, code: &str) -> Vec<Finding> {
    let tokens = tokens(code);
    let declarations = declarations(&tokens);
    let mut occurrences = HashMap::new();
    for declaration in &declarations {
        *occurrences.entry(declaration.key()).or_insert(0) += 1;
    }

    let mut counts = HashMap::new();
    let mut result = Vec::new();
    let line_counts = line_counts(code);
    for declaration in &declarations {
        let mut name = declaration.name.clone();
        if occurrences[&declaration.key()] > 1 {
            name.push_str(&format!("({})", declaration.signature.join(",")));
        }
        let occurrence = counts
            .entry((declaration.kind == Kind::Type, name.clone()))
            .or_insert(0);
        *occurrence += 1;
        if *occurrence > 1 {
            name.push_str(&format!("#{occurrence}"));
        }
        let subject = format!("{path}::{name}");
        for (rule, value, limit) in measurements(declaration, &tokens, &line_counts)
            .into_iter()
            .filter(|&(_, value, limit)| value > limit)
        {
            result
                .push(Finding::new(rule, subject.clone(), value, limit).at(path, declaration.line));
        }
    }
    result
}

fn declarations(tokens: &[Token<'_>]) -> Vec<Declaration> {
    let mut scopes: Vec<Scope> = Vec::new();
    let mut declarations = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        while scopes.last().is_some_and(|scope| scope.body.close <= index) {
            scopes.pop();
        }
        let declaration = match token.text {
            "class" | "struct" | "enum" | "actor" | "extension" | "protocol" => {
                type_declaration(tokens, index)
            }
            "func" | "init" | "deinit" | "subscript" => function(tokens, index),
            "var" => {
                scopes.extend(collect_property(tokens, index, &scopes, &mut declarations));
                None
            }
            _ => None,
        };
        if let Some(declaration) = declaration {
            add_declaration(tokens, &mut scopes, &mut declarations, declaration);
        }
    }
    declarations
}

fn type_declaration(tokens: &[Token<'_>], index: usize) -> Option<Declaration> {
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
    Some(Declaration {
        name: joined(&tokens[index + 1..end]),
        signature: vec![joined(&tokens[end..body.open])],
        arguments: 0,
        line: tokens[index].line,
        body: Some(body),
        kind: Kind::Type,
        depth: 0,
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
        let body = header_body(tokens, cursor).and_then(|open| Body::at(tokens, open));
        return Some(Declaration::accessor(
            name,
            Vec::new(),
            tokens[index].line,
            body,
        ));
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
    if let Some(body) = body.filter(|body| body.open > close + 1) {
        signature.push(joined(&tokens[close + 1..body.open]));
    }
    Some(Declaration {
        name,
        signature,
        arguments,
        line: tokens[index].line,
        body,
        kind: if kind == "func" {
            Kind::Function
        } else {
            Kind::Callable
        },
        depth: 0,
    })
}

fn function_name_end(tokens: &[Token<'_>], start: usize) -> Option<usize> {
    if identifier(at(tokens, start)) {
        return Some(start + 1);
    }
    if !operator_token(at(tokens, start)) || at(tokens, start) == "(" {
        return None;
    }
    for end in start + 1..tokens.len() {
        match at(tokens, end) {
            "(" => return Some(end),
            "<" if identifier(at(tokens, end + 1))
                && angle_end(tokens, end, tokens.len())
                    .is_some_and(|close| at(tokens, close + 1) == "(") =>
            {
                return Some(end);
            }
            text if !operator_token(text) => return None,
            _ => {}
        }
    }
    None
}

fn operator_token(text: &str) -> bool {
    !text.contains(|character: char| character.is_alphanumeric() || character.is_whitespace())
        && !matches!(text, "{" | "}" | ")" | "[" | "]" | ";" | ":" | ",")
}

fn qualify(scopes: &[Scope], name: &str) -> String {
    scopes
        .iter()
        .map(|scope| scope.name.as_str())
        .chain([name])
        .collect::<Vec<_>>()
        .join(".")
}

fn add_declaration(
    tokens: &[Token<'_>],
    scopes: &mut Vec<Scope>,
    declarations: &mut Vec<Declaration>,
    mut declaration: Declaration,
) {
    let name = declaration.name;
    declaration.name = qualify(scopes, &name);
    let kind = declaration.kind;
    if kind != Kind::Callable {
        declaration.depth = scopes.iter().filter(|scope| scope.kind == kind).count();
    }
    if let Some(body) = declaration.body {
        if kind == Kind::Callable && name == "subscript" && has_accessors(tokens, body) {
            collect_accessors(
                tokens,
                &declaration.name,
                body,
                &declaration.signature,
                declarations,
            );
            declaration.body = None;
        }
        scopes.push(Scope { name, body, kind });
    }
    declarations.push(declaration);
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
    if has_accessors(tokens, body) {
        collect_accessors(tokens, &qualified, body, &[], declarations);
    } else if !property_has_initializer(tokens, index + 2, body.open) {
        declarations.push(Declaration::accessor(
            format!("{qualified}.get"),
            Vec::new(),
            tokens[index].line,
            Some(body),
        ));
    } else {
        return None;
    }
    Some(Scope {
        name: name.to_owned(),
        body,
        kind: Kind::Callable,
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
        cursor = match at(tokens, cursor) {
            "@" if at(tokens, cursor + 2) == "(" && identifier(at(tokens, cursor + 1)) => {
                next_group(tokens, cursor + 2)
            }
            "@" if identifier(at(tokens, cursor + 1)) => cursor + 2,
            "mutating" | "nonmutating" => cursor + 1,
            _ => return cursor,
        };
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
            declarations.push(Declaration::accessor(
                format!("{name}.{accessor}"),
                signature.to_vec(),
                tokens[cursor].line,
                Some(body),
            ));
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
