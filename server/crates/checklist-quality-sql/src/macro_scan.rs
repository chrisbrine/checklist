use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{Block, Expr, Token};

use crate::index::FileCollector;
use crate::index_helpers::{SqlxImports, classify_call, macro_sql_arg_index};
use crate::macros::parse_args;

impl FileCollector<'_> {
    pub(crate) fn scan_macro_tokens(&mut self, stream: TokenStream) {
        if let Ok(exprs) = syn::parse::Parser::parse2(
            Punctuated::<Expr, Token![,]>::parse_terminated,
            stream.clone(),
        ) {
            exprs.iter().for_each(|expr| self.visit_expr(expr));
            return;
        }
        let braced: TokenStream =
            TokenTree::Group(Group::new(Delimiter::Brace, stream.clone())).into();
        if let Ok(block) = syn::parse2::<Block>(braced) {
            self.visit_block(&block);
            return;
        }
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        let chunks = split_top_commas(&trees);
        if chunks.len() > 1 {
            chunks
                .into_iter()
                .for_each(|chunk| self.scan_macro_tokens(chunk));
            return;
        }
        self.scan_token_trees(&trees);
    }

    fn scan_token_trees(&mut self, trees: &[TokenTree]) {
        let mut idx = 0;
        while idx < trees.len() {
            idx = self.step_token_tree(trees, idx);
        }
    }

    fn step_token_tree(&mut self, trees: &[TokenTree], idx: usize) -> usize {
        if let Some(next) = self.try_token_sql_site(trees, idx) {
            return next;
        }
        if let TokenTree::Group(group) = &trees[idx] {
            self.scan_macro_tokens(group.stream());
        }
        idx + 1
    }

    fn try_token_sql_site(&mut self, trees: &[TokenTree], idx: usize) -> Option<usize> {
        let head = match_sql_head(trees, idx, &self.imports)?;
        let pos = skip_turbofish(trees, head.after);
        if let (Some(TokenTree::Punct(bang)), Some(TokenTree::Group(group))) =
            (trees.get(pos), trees.get(pos + 1))
            && bang.as_char() == '!'
        {
            self.record_token_macro(head.line, head.kind, group.stream());
            return Some(pos + 2);
        }
        if let Some(TokenTree::Group(group)) = trees.get(pos)
            && group.delimiter() == Delimiter::Parenthesis
        {
            self.record_token_call(head.line, head.kind, head.is_builder, group.stream());
            return Some(pos + 1);
        }
        None
    }

    fn record_token_macro(&mut self, line: usize, kind: String, tokens: TokenStream) {
        let args = parse_args(tokens.clone());
        let arg_idx = macro_sql_arg_index(&kind);
        let arg = args
            .get(arg_idx)
            .cloned()
            .unwrap_or_else(|| Expr::Verbatim(tokens));
        self.record_site(line, format!("{kind}!"), arg, false);
    }

    fn record_token_call(
        &mut self,
        line: usize,
        kind: String,
        is_builder: bool,
        tokens: TokenStream,
    ) {
        let args = parse_args(tokens.clone());
        let arg = args
            .first()
            .cloned()
            .unwrap_or_else(|| Expr::Verbatim(tokens));
        self.record_site(line, kind, arg, is_builder);
        for expr in &args {
            self.visit_expr(expr);
        }
    }
}

struct SqlHead {
    line: usize,
    kind: String,
    is_builder: bool,
    after: usize,
}

fn match_sql_head(trees: &[TokenTree], idx: usize, imports: &SqlxImports) -> Option<SqlHead> {
    if let Some((prefix, name, after, line)) = two_seg_path(trees, idx) {
        let segs = [prefix, name];
        if let Some((kind, is_builder)) = classify_call(&segs, imports) {
            return Some(SqlHead {
                line,
                kind,
                is_builder,
                after,
            });
        }
    }
    if preceded_by_dot_or_colon(trees, idx) {
        return None;
    }
    let TokenTree::Ident(ident) = trees.get(idx)? else {
        return None;
    };
    let segs = [ident.to_string()];
    let (kind, is_builder) = classify_call(&segs, imports)?;
    Some(SqlHead {
        line: ident.span().start().line,
        kind,
        is_builder,
        after: idx + 1,
    })
}

fn two_seg_path(trees: &[TokenTree], idx: usize) -> Option<(String, String, usize, usize)> {
    let TokenTree::Ident(first) = trees.get(idx)? else {
        return None;
    };
    let (TokenTree::Punct(c1), TokenTree::Punct(c2)) = (trees.get(idx + 1)?, trees.get(idx + 2)?)
    else {
        return None;
    };
    let TokenTree::Ident(second) = trees.get(idx + 3)? else {
        return None;
    };
    (c1.as_char() == ':' && c2.as_char() == ':').then(|| {
        (
            first.to_string(),
            second.to_string(),
            idx + 4,
            first.span().start().line,
        )
    })
}

fn preceded_by_dot_or_colon(trees: &[TokenTree], idx: usize) -> bool {
    idx > 0
        && matches!(
            &trees[idx - 1],
            TokenTree::Punct(p) if matches!(p.as_char(), '.' | ':')
        )
}

fn skip_turbofish(trees: &[TokenTree], start: usize) -> usize {
    let (Some(TokenTree::Punct(c1)), Some(TokenTree::Punct(c2)), Some(TokenTree::Punct(lt))) =
        (trees.get(start), trees.get(start + 1), trees.get(start + 2))
    else {
        return start;
    };
    if c1.as_char() != ':' || c2.as_char() != ':' || lt.as_char() != '<' {
        return start;
    }
    let mut depth = 1usize;
    let mut idx = start + 3;
    while idx < trees.len() && depth > 0 {
        if let TokenTree::Punct(p) = &trees[idx] {
            match p.as_char() {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => (),
            }
        }
        idx += 1;
    }
    if depth == 0 { idx } else { start }
}

fn split_top_commas(trees: &[TokenTree]) -> Vec<TokenStream> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for tree in trees {
        if matches!(tree, TokenTree::Punct(p) if p.as_char() == ',') {
            flush_chunk(&mut cur, &mut out);
        } else {
            cur.push(tree.clone());
        }
    }
    flush_chunk(&mut cur, &mut out);
    out
}

fn flush_chunk(cur: &mut Vec<TokenTree>, out: &mut Vec<TokenStream>) {
    if !cur.is_empty() {
        out.push(cur.drain(..).collect());
    }
}
