use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};

pub(super) fn suppressions(tokens: TokenStream) -> Vec<Span> {
    let mut spans = Vec::new();
    scan(tokens, &mut spans);
    spans
}

fn scan(tokens: TokenStream, spans: &mut Vec<Span>) {
    let mut attribute = false;
    for token in tokens {
        match token {
            TokenTree::Group(group) => {
                scan_group(group, attribute, spans);
                attribute = false;
            }
            TokenTree::Punct(punct) if attribute && punct.as_char() == '!' => (),
            TokenTree::Punct(punct) => attribute = punct.as_char() == '#',
            _ => attribute = false,
        }
    }
}

fn scan_group(group: proc_macro2::Group, attribute: bool, spans: &mut Vec<Span>) {
    if attribute && group.delimiter() == Delimiter::Bracket {
        spans.extend(suppression_span(
            &group.stream().into_iter().collect::<Vec<_>>(),
        ));
    }
    scan(group.stream(), spans);
}

fn suppression_span(tokens: &[TokenTree]) -> Option<Span> {
    if let Some(TokenTree::Punct(marker)) = tokens.first()
        && marker.as_char() == '$'
    {
        return Some(marker.span());
    }
    let [TokenTree::Ident(name), TokenTree::Group(args)] = tokens else {
        return None;
    };
    if args.delimiter() != Delimiter::Parenthesis {
        return None;
    }
    match super::item_info::ident_name(name).as_str() {
        "allow" | "expect" => Some(name.span()),
        "cfg_attr" => args
            .stream()
            .into_iter()
            .collect::<Vec<_>>()
            .split(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == ','))
            .skip(1)
            .find_map(suppression_span),
        _ => None,
    }
}
