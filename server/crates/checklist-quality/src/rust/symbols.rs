use std::collections::{BTreeMap, BTreeSet};

use syn::{Meta, punctuated::Punctuated, token::Comma};

use super::{Declaration, RustFile, Tree};
use crate::Finding;
use crate::manifests::is_fixture_feature;

type SourceMap<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

#[derive(Default)]
struct ReferenceIndex<'a> {
    any: SourceMap<'a>,
    production: SourceMap<'a>,
}

pub(crate) fn findings(tree: &Tree) -> Vec<Finding> {
    let files = tree
        .files
        .iter()
        .filter(|(_, source)| source.owned)
        .filter_map(|(path, source)| {
            source
                .rust
                .as_ref()
                .map(|rust| (path.as_str(), rust, source.test_only))
        });
    let mut findings = audit(files);
    findings.extend(
        tree.files
            .values()
            .filter(|source| !source.owned)
            .filter_map(|source| source.rust.as_ref())
            .flat_map(|rust| rust.suppressions.iter().cloned()),
    );
    findings
}

pub(super) fn audit<'a>(
    files: impl Iterator<Item = (&'a str, &'a RustFile, bool)> + Clone,
) -> Vec<Finding> {
    let mut index = ReferenceIndex::default();
    for (path, file, test_only) in files.clone() {
        index.add(path, file, test_only);
    }
    let mut results = Vec::new();
    for (path, file, test_only) in files {
        results.extend(file.suppressions.iter().cloned());
        for item in &file.declarations {
            results.extend(index.item_findings(path, file, item, test_only));
        }
    }
    results
}

impl<'a> ReferenceIndex<'a> {
    fn add(&mut self, path: &'a str, file: &'a RustFile, test_only: bool) {
        add_file_references(self, path, file, test_only);
    }

    fn item_findings(
        &self,
        path: &str,
        file: &RustFile,
        item: &Declaration,
        test_only: bool,
    ) -> impl Iterator<Item = Finding> {
        let mut rules = [None, None];
        let other_files = self.any.get(item.name.as_str());
        if item.public && !other_file(other_files, path) && !self.exposed_type(path, file, item) {
            rules[0] = Some("rust-unused-public");
        }
        if !item.test_only && !test_only && self.used_only_in_tests(path, file, item) {
            rules[1] = Some("rust-production-test-only");
        }
        rules
            .into_iter()
            .flatten()
            .map(|rule| Finding::new(rule, &item.subject, 1, 0).at(path, item.range.start.0))
    }

    fn exposed_type(&self, path: &str, file: &RustFile, item: &Declaration) -> bool {
        is_exposed_type(self, path, file, item)
    }

    fn used_only_in_tests(&self, path: &str, file: &RustFile, item: &Declaration) -> bool {
        is_used_only_in_tests(self, path, file, item)
    }
}

fn add_file_references<'a>(index: &mut ReferenceIndex<'a>, path: &'a str, file: &'a RustFile, test_only: bool) {
    for (name, references) in &file.references {
        index.any.entry(name).or_default().insert(path);
        if !test_only && references.iter().any(|r| !r.test_only) { index.production.entry(name).or_default().insert(path); }
    }
}

fn is_exposed_type(index: &ReferenceIndex<'_>, path: &str, file: &RustFile, item: &Declaration) -> bool {
    let Some(references) = file.references.get(&item.name) else { return false };
    file.api_types.iter().any(|(sig, owner)| {
        item.name != *owner && other_file(index.any.get(owner.as_str()), path) && references.iter().any(|r| sig.contains(r.point))
    })
}

fn is_used_only_in_tests(
    index: &ReferenceIndex<'_>,
    path: &str,
    file: &RustFile,
    item: &Declaration,
) -> bool {
    if item.derived_use || other_file(index.production.get(item.name.as_str()), path) {
        return false;
    }
    let references = file
        .references
        .get(&item.name)
        .into_iter()
        .flatten()
        .filter(|reference| !item.range.contains(reference.point));
    let mut has_use = other_file(index.any.get(item.name.as_str()), path);
    for reference in references {
        if !reference.test_only {
            return false;
        }
        has_use = true;
    }
    has_use
}

pub(super) fn wasm_export(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute
            .path()
            .segments
            .iter()
            .map(|part| part.ident.to_string())
            .eq(["wasm_bindgen", "prelude", "wasm_bindgen"])
    })
}

fn other_file(paths: Option<&BTreeSet<&str>>, candidate: &str) -> bool {
    paths.is_some_and(|paths| paths.len() > usize::from(paths.contains(candidate)))
}

pub(super) fn metas(list: &syn::MetaList) -> Option<Punctuated<Meta, Comma>> {
    list.parse_args_with(Punctuated::parse_terminated).ok()
}

pub(super) fn has_serde_derive(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter_map(|attribute| match &attribute.meta {
            Meta::List(list) if list.path.is_ident("derive") => metas(list),
            _ => None,
        })
        .flatten()
        .any(|meta| {
            matches!(meta, Meta::Path(path) if path.segments.last().is_some_and(|segment|
                segment.ident == "Serialize" || segment.ident == "Deserialize"))
        })
}

pub(super) fn serde_default(attribute: &syn::Attribute) -> Option<syn::Path> {
    let Meta::List(list) = &attribute.meta else {
        return None;
    };
    if !list.path.is_ident("serde") {
        return None;
    }
    metas(list)?.into_iter().find_map(|meta| {
        let Meta::NameValue(pair) = meta else {
            return None;
        };
        let syn::Expr::Lit(literal) = pair.value else {
            return None;
        };
        let syn::Lit::Str(value) = literal.lit else {
            return None;
        };
        if !pair.path.is_ident("default") {
            return None;
        }
        value.parse().ok()
    })
}

pub(super) fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        let path = attribute.path();
        let harness = path.segments.last().is_some_and(|segment| {
            ["test", "test_case", "rstest"]
                .iter()
                .any(|name| segment.ident == *name)
        });
        harness || disabled_outside_test(&attribute.meta)
    })
}

fn disabled_outside_test(meta: &Meta) -> bool {
    let Meta::List(list) = meta else { return false };
    list.path.is_ident("cfg")
        && list
            .parse_args::<Meta>()
            .ok()
            .and_then(|condition| in_production(&condition))
            == Some(false)
}

fn in_production(meta: &Meta) -> Option<bool> {
    match meta {
        Meta::Path(path) if path.is_ident("test") => Some(false),
        Meta::NameValue(pair) if pair.path.is_ident("feature") => fixture_predicate(&pair.value),
        Meta::List(list) => group_in_production(list),
        _ => None,
    }
}

fn fixture_predicate(value: &syn::Expr) -> Option<bool> {
    let syn::Expr::Lit(literal) = value else {
        return None;
    };
    let syn::Lit::Str(feature) = &literal.lit else {
        return None;
    };
    is_fixture_feature(&feature.value()).then_some(false)
}

fn group_in_production(list: &syn::MetaList) -> Option<bool> {
    let predicates = metas(list)?;
    let values = predicates.iter().map(in_production);
    if list.path.is_ident("all") {
        combine(values, false)
    } else if list.path.is_ident("any") {
        combine(values, true)
    } else if list.path.is_ident("not") && predicates.len() == 1 {
        values.into_iter().next().flatten().map(|value| !value)
    } else {
        None
    }
}

fn combine(values: impl Iterator<Item = Option<bool>>, decisive: bool) -> Option<bool> {
    let mut undecided = false;
    for value in values {
        match value {
            Some(value) if value == decisive => return Some(decisive),
            None => undecided = true,
            _ => {}
        }
    }
    (!undecided).then_some(!decisive)
}

pub(super) fn suppression(
    path: &str,
    subject: &str,
    meta: &Meta,
    leaf: bool,
    findings: &mut Vec<Finding>,
) {
    let Meta::List(list) = meta else { return };
    let Some(parts) = metas(list) else { return };
    if list.path.is_ident("cfg_attr") {
        for nested in parts.iter().skip(1) {
            suppression(path, subject, nested, leaf, findings);
        }
        return;
    }
    let allow = list.path.is_ident("allow");
    if !allow && !list.path.is_ident("expect") {
        return;
    }
    let line = syn::spanned::Spanned::span(list).start().line;
    for lint in parts.iter().filter_map(lint_path) {
        let mut finding = if allow {
            Finding::new("rust-allow", format!("{subject}#{lint}"), 1, 0)
        } else {
            Finding::new(&format!("rust-expect:{lint}"), subject, 1, 0)
        };
        finding.expect = !allow;
        findings.push(finding.at(path, line));
    }
    if !allow && !leaf {
        findings.push(Finding::new("rust-expect-scope", subject, 1, 0).at(path, line));
    }
    if !allow && !parts.iter().any(has_reason) {
        findings.push(Finding::new("rust-expect-reason", subject, 1, 0).at(path, line));
    }
}

fn lint_path(meta: &Meta) -> Option<String> {
    let Meta::Path(path) = meta else { return None };
    Some(
        path.segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

fn has_reason(meta: &Meta) -> bool {
    let Meta::NameValue(pair) = meta else {
        return false;
    };
    let syn::Expr::Lit(literal) = &pair.value else {
        return false;
    };
    let syn::Lit::Str(value) = &literal.lit else {
        return false;
    };
    pair.path.is_ident("reason") && !value.value().trim().is_empty()
}
