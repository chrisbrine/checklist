use std::collections::BTreeMap;

use proc_macro2::{Group, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::{Expr, Macro, Token};

use crate::eval::{Ctx, Evaluator};
use crate::format::{MAX_VARIANTS, Val, interpolate_format, product};
use crate::index::{MacroArm, Program};
use crate::index_helpers::{join_path, parent_path, take_macro_prefix};

pub(crate) fn ev_macro(eval: &mut Evaluator<'_>, mac: &Macro, ctx: &Ctx, depth: usize) -> Vec<Val> {
    let Some(name) = mac.path.segments.last().map(|s| s.ident.to_string()) else {
        return vec![Val::Unresolved("macro".into())];
    };
    match name.as_str() {
        "include_str" => eval_include_str(eval, mac, ctx, depth),
        "concat" => eval_concat(eval, mac, ctx, depth),
        "format" => eval_format(eval, mac, ctx, depth),
        "vec" => vec![Val::List(
            parse_args(mac.tokens.clone())
                .iter()
                .map(|a| eval.ev(a, ctx, depth + 1))
                .collect(),
        )],
        _ => eval_user_macro(eval, &name, mac, ctx, depth),
    }
}

pub(crate) fn parse_args(tokens: TokenStream) -> Vec<Expr> {
    syn::parse::Parser::parse2(Punctuated::<Expr, Token![,]>::parse_terminated, tokens)
        .map(|list| list.into_iter().collect())
        .unwrap_or_default()
}

fn eval_include_str(eval: &mut Evaluator<'_>, mac: &Macro, ctx: &Ctx, depth: usize) -> Vec<Val> {
    let args = parse_args(mac.tokens.clone());
    let Some(first) = args.first() else {
        return vec![Val::Unresolved("include_str".into())];
    };
    let dir = parent_path(&eval.program.files[ctx.file].path);
    eval.ev(first, ctx, depth + 1)
        .into_iter()
        .map(|val| resolve_include_path(eval.program, dir, val))
        .collect()
}

pub(crate) fn resolve_include_path(program: &Program, base_dir: &str, val: Val) -> Val {
    let Val::Str(rel, _) = val else {
        return Val::Unresolved("include?".into());
    };
    let path = join_path(base_dir, &rel);
    program
        .sql_files
        .get(&path)
        .map(|sql| Val::Str(sql.clone(), Some(path.clone())))
        .unwrap_or_else(|| Val::Unresolved(format!("include:{path}")))
}

fn eval_concat(eval: &mut Evaluator<'_>, mac: &Macro, ctx: &Ctx, depth: usize) -> Vec<Val> {
    let parts: Vec<Vec<Val>> = parse_args(mac.tokens.clone())
        .iter()
        .map(|a| eval.ev(a, ctx, depth + 1))
        .collect();
    product(&parts)
        .into_iter()
        .map(|combo| join_str_combo(&combo))
        .collect()
}

fn join_str_combo(combo: &[Val]) -> Val {
    let mut text = String::new();
    for item in combo {
        let Some(piece) = item.as_str() else {
            return Val::Unresolved("concat".into());
        };
        text.push_str(piece);
    }
    Val::str_val(text)
}

pub(crate) fn eval_format_args(
    eval: &mut Evaluator<'_>,
    args: &[Expr],
    ctx: &Ctx,
    depth: usize,
) -> Vec<Val> {
    let Some((fmt_expr, rest)) = args.split_first() else {
        return vec![Val::Unresolved("format".into())];
    };
    let mut positional = Vec::new();
    let mut named = BTreeMap::new();
    for arg in rest {
        if let Expr::Assign(a) = arg
            && let Expr::Path(p) = a.left.as_ref()
            && let Some(ident) = p.path.get_ident()
        {
            named.insert(ident.to_string(), eval.ev(&a.right, ctx, depth + 1));
        } else {
            positional.push(eval.ev(arg, ctx, depth + 1));
        }
    }
    let mut out = Vec::new();
    for fmt_val in eval.ev(fmt_expr, ctx, depth + 1) {
        extend_format(eval, &fmt_val, &positional, &named, (ctx, depth), &mut out);
    }
    out.truncate(MAX_VARIANTS);
    out
}

fn extend_format(
    eval: &mut Evaluator<'_>,
    fmt_val: &Val,
    positional: &[Vec<Val>],
    named: &BTreeMap<String, Vec<Val>>,
    state: (&Ctx, usize),
    out: &mut Vec<Val>,
) {
    let (ctx, depth) = state;
    let Some(fmt) = fmt_val.as_str() else {
        out.push(Val::Unresolved("format".into()));
        return;
    };
    out.extend(interpolate_format(fmt, positional, named, &mut |name| {
        eval.ev_ident(name, ctx, depth + 1)
    }));
}

fn eval_format(eval: &mut Evaluator<'_>, mac: &Macro, ctx: &Ctx, depth: usize) -> Vec<Val> {
    eval_format_args(eval, &parse_args(mac.tokens.clone()), ctx, depth)
}

fn eval_user_macro(
    eval: &mut Evaluator<'_>,
    name: &str,
    mac: &Macro,
    ctx: &Ctx,
    depth: usize,
) -> Vec<Val> {
    let Some((def_file, arms)) = find_macro(eval.program, ctx.file, name) else {
        return vec![Val::Unresolved(format!("macro:{name}"))];
    };
    let (prefix, arg_streams) = split_macro_call(mac.tokens.clone());
    let Some(arm) = arms
        .iter()
        .find(|arm| arm.prefix == prefix && arm.params.len() == arg_streams.len())
    else {
        return vec![Val::Unresolved(format!("macro-nomatch:{name}"))];
    };
    let subs: BTreeMap<&str, TokenStream> = arm
        .params
        .iter()
        .zip(arg_streams)
        .map(|(p, t)| (p.as_str(), t))
        .collect();
    let expanded = substitute_tokens(arm.body.clone(), &subs);
    let Ok(expr) = syn::parse2::<Expr>(expanded) else {
        return vec![Val::Unresolved(format!("macro-parse:{name}"))];
    };
    eval.ev(&expr, &Ctx::at_file(def_file), depth + 1)
}

fn find_macro<'a>(
    program: &'a Program,
    file: usize,
    name: &str,
) -> Option<(usize, &'a [MacroArm])> {
    let cands = program.macros.get(name)?;
    let crate_name = &program.files[file].crate_name;
    cands
        .iter()
        .find(|(f, _)| *f == file)
        .or_else(|| {
            cands
                .iter()
                .find(|(f, _)| program.files[*f].crate_name == *crate_name)
        })
        .or_else(|| cands.first())
        .map(|(f, arms)| (*f, arms.as_slice()))
}

fn split_macro_call(stream: TokenStream) -> (Option<String>, Vec<TokenStream>) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let (prefix, start) = take_macro_prefix(&trees);
    let mut args = Vec::new();
    let mut cur = Vec::new();
    for tree in trees.into_iter().skip(start) {
        if matches!(&tree, TokenTree::Punct(p) if p.as_char() == ',') {
            flush_tokens(&mut cur, &mut args);
        } else {
            cur.push(tree);
        }
    }
    flush_tokens(&mut cur, &mut args);
    (prefix, args)
}

fn flush_tokens(cur: &mut Vec<TokenTree>, args: &mut Vec<TokenStream>) {
    if !cur.is_empty() {
        args.push(cur.drain(..).collect());
    }
}

fn substitute_tokens(stream: TokenStream, subs: &BTreeMap<&str, TokenStream>) -> TokenStream {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < trees.len() {
        if let (Some(TokenTree::Punct(d)), Some(TokenTree::Ident(n))) =
            (trees.get(idx), trees.get(idx + 1))
            && d.as_char() == '$'
            && let Some(rep) = subs.get(n.to_string().as_str())
        {
            out.extend(rep.clone());
            idx += 2;
            continue;
        }
        out.push(match &trees[idx] {
            TokenTree::Group(g) => TokenTree::Group(Group::new(
                g.delimiter(),
                substitute_tokens(g.stream(), subs),
            )),
            other => other.clone(),
        });
        idx += 1;
    }
    out.into_iter().collect()
}
