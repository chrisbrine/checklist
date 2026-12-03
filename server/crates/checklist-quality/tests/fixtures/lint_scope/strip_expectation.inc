extern crate proc_macro;

use proc_macro::TokenStream;

#[proc_macro_attribute]
pub fn strip_expectation(_: TokenStream, item: TokenStream) -> TokenStream {
    // Skip the leading attribute and preserve all remaining tokens and spans.
    item.into_iter().skip(2).collect()
}

#[proc_macro_attribute]
pub fn nest_sibling(_: TokenStream, module: TokenStream) -> TokenStream {
    use proc_macro::{Delimiter, Group, TokenTree};

    let mut module: Vec<_> = module.into_iter().collect();
    let Some(TokenTree::Group(items)) = module.pop() else {
        panic!("expected inline module");
    };
    let mut items = items.stream().into_iter();
    let mut first = Vec::new();
    let mut body = loop {
        let token = items.next().expect("expected first function");
        if let TokenTree::Group(group) = &token {
            if group.delimiter() == Delimiter::Brace {
                break group.stream();
            }
        }
        first.push(token);
    };
    // Keep the second function's original spans and strip its expectation.
    body.extend(items.skip(2));
    body.extend("second();".parse::<TokenStream>().unwrap());
    first.push(TokenTree::Group(Group::new(Delimiter::Brace, body)));
    module.push(TokenTree::Group(Group::new(
        Delimiter::Brace,
        first.into_iter().collect(),
    )));
    module.into_iter().collect()
}
