use syn::{Expr, Lit, Macro, Meta, spanned::Spanned};

use crate::Finding;

use super::{RustFile, symbols::metas};

pub(super) fn paths(meta: &Meta) -> Vec<String> {
    match meta {
        Meta::NameValue(pair) if pair.path.is_ident("path") => {
            literal(&pair.value).into_iter().collect()
        }
        Meta::List(list) if list.path.is_ident("cfg_attr") => metas(list)
            .into_iter()
            .flatten()
            .skip(1)
            .flat_map(|nested| paths(&nested))
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn include_path(node: &Macro) -> Option<String> {
    let input = node.parse_body::<Expr>().ok()?;
    if let Some(path) = literal(&input) {
        return Some(path);
    }
    let Expr::Macro(expr) = input else {
        return None;
    };
    if !expr.mac.path.is_ident("concat") {
        return None;
    }
    let expressions = expr
        .mac
        .parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated)
        .ok()?;
    expressions
        .iter()
        .map(literal)
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.concat())
}

fn literal(expr: &Expr) -> Option<String> {
    let Expr::Lit(literal) = expr else {
        return None;
    };
    let Lit::Str(text) = &literal.lit else {
        return None;
    };
    Some(text.value())
}

pub(super) fn file_stem(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

pub(super) fn unresolved(file: &mut RustFile, scope: &str, node: &Macro) {
    file.suppressions.push(
        Finding::new("rust-unresolved-include", scope, 1, 0)
            .at(&file.path, node.span().start().line),
    );
}
