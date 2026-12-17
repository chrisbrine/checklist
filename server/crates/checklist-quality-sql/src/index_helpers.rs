use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Attribute, Block, Expr, FnArg, Macro, Pat, UseTree};

use crate::index::{FnDef, MacroArm};
use crate::macros::parse_args;

const QUERY_FNS: &[&str] = &[
    "query",
    "query_as",
    "query_scalar",
    "query_with",
    "query_as_with",
    "query_scalar_with",
    "raw_sql",
    "query_file",
    "query_file_as",
    "query_file_scalar",
    "query_unchecked",
    "query_as_unchecked",
    "query_scalar_unchecked",
    "query_file_unchecked",
    "query_file_as_unchecked",
    "query_file_scalar_unchecked",
];

#[derive(Default)]
pub(crate) struct SqlxImports {
    pub(crate) fns: BTreeMap<String, String>,
    pub(crate) builders: BTreeSet<String>,
    pub(crate) modules: BTreeSet<String>,
}

pub(crate) fn crate_of(path: &str) -> String {
    let mut parts = path.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("server"), Some("crates"), Some(name)) => name.to_owned(),
        _ => path.to_owned(),
    }
}

const EXCLUDED_SUBSTRS: &[&str] = &[
    "/checklist-difftest/",
    "/checklist-quality/",
    "/checklist-quality-compiler/",
    "/checklist-quality-sql/",
    "/tests/",
    "/benches/",
    "test_support",
    "/fixture",
];

pub(crate) fn is_excluded_file(path: &str, test_only: bool) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    test_only
        || EXCLUDED_SUBSTRS.iter().any(|s| path.contains(s))
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
        || name.starts_with("test_")
}

pub(crate) fn fn_def(sig: &syn::Signature, body: &Block) -> FnDef {
    let mut has_self = false;
    let mut params = Vec::new();
    for input in &sig.inputs {
        match input {
            FnArg::Receiver(_) => has_self = true,
            FnArg::Typed(pat) => params.push(pat_name(&pat.pat).unwrap_or_default()),
        }
    }
    FnDef {
        name: sig.ident.to_string(),
        line: sig.ident.span().start().line,
        params,
        has_self,
        body: body.stmts.as_slice().into(),
    }
}

pub(crate) fn pat_name(pat: &Pat) -> Option<String> {
    match pat {
        Pat::Ident(i) => Some(i.ident.to_string()),
        Pat::Reference(r) => pat_name(&r.pat),
        Pat::Type(t) => pat_name(&t.pat),
        _ => None,
    }
}

pub(crate) fn classify_call(segs: &[String], imports: &SqlxImports) -> Option<(String, bool)> {
    let n = segs.len();
    if n >= 2
        && (segs[n - 2] == "sqlx" || imports.modules.contains(&segs[n - 2]))
        && QUERY_FNS.contains(&segs[n - 1].as_str())
    {
        Some((segs[n - 1].clone(), false))
    } else if n >= 2
        && (segs[n - 2] == "QueryBuilder" || imports.builders.contains(&segs[n - 2]))
        && segs[n - 1] == "new"
    {
        Some(("QueryBuilder".into(), true))
    } else if n == 1
        && let Some(canonical) = imports.fns.get(&segs[0])
    {
        Some((canonical.clone(), false))
    } else {
        None
    }
}

pub(crate) fn macro_sql_arg_index(kind: &str) -> usize {
    usize::from(matches!(
        kind,
        "query_as" | "query_file_as" | "query_as_unchecked" | "query_file_as_unchecked"
    ))
}

pub(crate) fn classify_macro(mac: &Macro, imports: &SqlxImports) -> Option<(String, Expr)> {
    let segs: Vec<String> = mac
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    let (kind, _) = classify_call(&segs, imports)?;
    let args = parse_args(mac.tokens.clone());
    let idx = macro_sql_arg_index(&kind);
    let arg = args
        .get(idx)
        .cloned()
        .unwrap_or_else(|| Expr::Verbatim(mac.tokens.clone()));
    Some((format!("{kind}!"), arg))
}

pub(crate) fn bare_sqlx_imports(syntax: &syn::File) -> SqlxImports {
    let mut collector = ImportCollector::default();
    collector.visit_file(syntax);
    collector.imports
}

#[derive(Default)]
struct ImportCollector {
    imports: SqlxImports,
    in_test: bool,
}

impl<'ast> Visit<'ast> for ImportCollector {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let was = self.in_test;
        self.in_test |= has_test_attr(&node.attrs);
        visit::visit_item_mod(self, node);
        self.in_test = was;
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let was = self.in_test;
        self.in_test |= has_test_attr(&node.attrs);
        visit::visit_item_fn(self, node);
        self.in_test = was;
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let was = self.in_test;
        self.in_test |= has_test_attr(&node.attrs);
        visit::visit_item_impl(self, node);
        self.in_test = was;
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        if !self.in_test && !has_test_attr(&node.attrs) {
            let mut prefix = Vec::new();
            collect_use_tree(&node.tree, &mut prefix, &mut self.imports);
        }
    }
}

fn collect_use_tree(tree: &UseTree, prefix: &mut Vec<String>, out: &mut SqlxImports) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect_use_tree(&path.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Group(group) => {
            for item in &group.items {
                collect_use_tree(item, prefix, out);
            }
        }
        UseTree::Name(name) => {
            let ident = name.ident.to_string();
            record_use_leaf(prefix, &ident, &ident, out);
        }
        UseTree::Rename(rename) => {
            record_use_leaf(
                prefix,
                &rename.ident.to_string(),
                &rename.rename.to_string(),
                out,
            );
        }
        UseTree::Glob(_) if prefix.as_slice() == ["sqlx"] => {
            for &name in QUERY_FNS {
                out.fns.insert(name.to_owned(), name.to_owned());
            }
            out.builders.insert("QueryBuilder".to_owned());
        }
        UseTree::Glob(_) => (),
    }
}

fn record_use_leaf(prefix: &[String], orig: &str, alias: &str, out: &mut SqlxImports) {
    if prefix.is_empty() && orig == "sqlx" {
        out.modules.insert(alias.to_owned());
        return;
    }
    if prefix.first().map(String::as_str) != Some("sqlx") {
        return;
    }
    if prefix.len() == 1 && orig == "self" {
        out.modules.insert(alias.to_owned());
    } else if orig == "QueryBuilder" {
        out.builders.insert(alias.to_owned());
    } else if QUERY_FNS.contains(&orig) {
        out.fns.insert(alias.to_owned(), orig.to_owned());
    }
}

pub(crate) fn has_test_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
            || (attr.path().is_ident("cfg")
                && attr.meta.require_list().is_ok_and(|list| {
                    let t = list.tokens.to_string().replace(' ', "");
                    t == "test" || t.contains("test,") || t.contains(",test")
                }))
    })
}

pub(crate) fn parse_macro_rules(stream: TokenStream) -> Vec<MacroArm> {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let (mut arms, mut idx) = (Vec::new(), 0);
    while idx + 3 < trees.len() {
        let arrow = matches!((&trees[idx + 1], &trees[idx + 2]),
            (TokenTree::Punct(a), TokenTree::Punct(b)) if a.as_char() == '=' && b.as_char() == '>');
        if arrow
            && let (TokenTree::Group(pat), TokenTree::Group(body)) = (&trees[idx], &trees[idx + 3])
            && pat.delimiter() != Delimiter::None
        {
            let (prefix, params) = parse_macro_pattern(pat.stream());
            arms.push(MacroArm {
                prefix,
                params,
                body: body.stream(),
            });
            idx += 4;
            continue;
        }
        idx += 1;
    }
    arms
}

pub(crate) fn take_macro_prefix(trees: &[TokenTree]) -> (Option<String>, usize) {
    match (trees.first(), trees.get(1)) {
        (Some(TokenTree::Punct(at)), Some(TokenTree::Ident(tag))) if at.as_char() == '@' => {
            (Some(format!("@{tag}")), 2)
        }
        _ => (None, 0),
    }
}

fn parse_macro_pattern(stream: TokenStream) -> (Option<String>, Vec<String>) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let (prefix, mut idx) = take_macro_prefix(&trees);
    let mut params = Vec::new();
    while idx + 1 < trees.len() {
        if let (TokenTree::Punct(d), TokenTree::Ident(n)) = (&trees[idx], &trees[idx + 1])
            && d.as_char() == '$'
        {
            params.push(n.to_string());
            idx += 2;
        } else {
            idx += 1;
        }
    }
    (prefix, params)
}

pub(crate) fn join_path(base: &str, part: &str) -> String {
    base.split('/')
        .chain(part.split('/'))
        .fold(Vec::new(), |mut acc, seg| {
            if seg == ".." {
                acc.pop();
            } else if !seg.is_empty() && seg != "." {
                acc.push(seg);
            }
            acc
        })
        .join("/")
}

pub(crate) fn parent_path(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}
