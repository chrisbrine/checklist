//! Zero-dependency test attribute macros that skip PG tests cleanly when the
//! disposable PostgreSQL environment variable is unset (no `process::exit(0)`).

#[cfg(feature = "difftest-fixture")]
use proc_macro::{Delimiter, Group, TokenStream, TokenTree};

/// Guard a `#[tokio::test]` (or sync `#[test]`) with `checklist_test_pg::has_disposable_db`.
#[cfg(feature = "difftest-fixture")]
#[proc_macro_attribute]
pub fn pg_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    wrap_test(attr, item, "has_disposable_db")
}

/// Guard a `#[tokio::test]` (or sync `#[test]`) with `checklist_test_pg::has_integration_db`.
#[cfg(feature = "difftest-fixture")]
#[proc_macro_attribute]
pub fn integration_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    wrap_test(attr, item, "has_integration_db")
}

#[cfg(feature = "difftest-fixture")]
fn wrap_test(attr: TokenStream, item: TokenStream, guard: &str) -> TokenStream {
    let mut trees: Vec<TokenTree> = item.into_iter().collect();
    let Some(TokenTree::Group(body)) = trees.pop() else {
        panic!("pg_test/integration_test requires a function item with a body block");
    };
    assert_eq!(
        body.delimiter(),
        Delimiter::Brace,
        "expected function body block"
    );
    let is_async = has_async_fn(&trees);
    let mut out = test_attr(is_async, attr);
    let guard_src = format!("if !::checklist_test_pg::{guard}(module_path!()) {{ return; }}");
    let mut new_body: TokenStream = guard_src.parse().expect("valid guard tokens");
    new_body.extend(body.stream());
    let mut wrapped = Group::new(Delimiter::Brace, new_body);
    wrapped.set_span(body.span());
    out.extend(trees);
    out.extend([TokenTree::Group(wrapped)]);
    out
}

#[cfg(feature = "difftest-fixture")]
fn has_async_fn(trees: &[TokenTree]) -> bool {
    trees.windows(2).any(|pair| {
        matches!(
            (&pair[0], &pair[1]),
            (TokenTree::Ident(a), TokenTree::Ident(b))
                if a.to_string() == "async" && b.to_string() == "fn"
        )
    })
}

#[cfg(feature = "difftest-fixture")]
fn test_attr(is_async: bool, attr: TokenStream) -> TokenStream {
    if !is_async {
        assert!(
            attr.is_empty(),
            "sync pg_test/integration_test does not accept tokio::test arguments"
        );
        return "#[test]".parse().expect("valid test attribute");
    }
    if attr.is_empty() {
        return "#[::tokio::test]"
            .parse()
            .expect("valid tokio::test attribute");
    }
    let mut inner: TokenStream = "::tokio::test".parse().expect("valid path");
    inner.extend([TokenTree::Group(Group::new(Delimiter::Parenthesis, attr))]);
    let mut out: TokenStream = "#".parse().expect("valid hash");
    out.extend([TokenTree::Group(Group::new(Delimiter::Bracket, inner))]);
    out
}
