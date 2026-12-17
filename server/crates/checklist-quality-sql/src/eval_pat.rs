use syn::{Expr, Lit, Pat};

use crate::format::{MAX_VARIANTS, Val};
use crate::index::{CallSite, FnDef, Program};
use crate::index_helpers::pat_name;

pub(crate) fn apply_append_step(vals: &[Val], optional: bool, chunks: &[Val]) -> Vec<Val> {
    let mut next = if optional { vals.to_vec() } else { Vec::new() };
    for base in vals {
        next.extend(chunks.iter().map(|chunk| append_val(base, chunk)));
    }
    next.truncate(MAX_VARIANTS);
    next
}

fn append_val(base: &Val, chunk: &Val) -> Val {
    match (base, chunk) {
        (Val::Str(text, origin), Val::Str(piece, _)) => {
            Val::Str(format!("{text}{piece}"), origin.clone())
        }
        (Val::Str(_, _), Val::Unresolved(reason)) => Val::Unresolved(reason.clone()),
        (Val::Str(text, origin), _) => Val::Str(format!("{text}⟨?⟩"), origin.clone()),
        _ => base.clone(),
    }
}

pub(crate) fn eval_lit(lit: &Lit) -> Vec<Val> {
    match lit {
        Lit::Str(s) => vec![Val::str_val(s.value())],
        Lit::ByteStr(b) => vec![Val::str_val(
            String::from_utf8_lossy(&b.value()).into_owned(),
        )],
        _ => vec![Val::Unresolved("lit".into())],
    }
}

pub(crate) fn is_diverging(expr: &Expr) -> bool {
    match expr {
        Expr::Return(_) => true,
        Expr::Path(p) => p.path.is_ident("None"),
        Expr::Macro(m) => m.mac.path.segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "unreachable" | "panic" | "bail"
            )
        }),
        Expr::Call(c) => matches!(c.func.as_ref(), Expr::Path(p) if p.path.is_ident("Err")),
        _ => false,
    }
}

pub(crate) fn path_is(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Path(p) => p.path.is_ident(name),
        Expr::Reference(r) => path_is(&r.expr, name),
        _ => false,
    }
}

fn pick_by_scope<'a, T>(
    program: &Program,
    file: usize,
    items: &[&'a T],
    file_of: impl Fn(&T) -> usize,
) -> Vec<&'a T> {
    let same: Vec<_> = items
        .iter()
        .copied()
        .filter(|item| file_of(item) == file)
        .collect();
    if !same.is_empty() {
        return same;
    }
    let crate_name = &program.files[file].crate_name;
    let in_crate: Vec<_> = items
        .iter()
        .copied()
        .filter(|item| program.files[file_of(item)].crate_name == *crate_name)
        .collect();
    if !in_crate.is_empty() {
        in_crate
    } else {
        items.to_vec()
    }
}

pub(crate) fn pick_scoped<'a, T>(
    program: &Program,
    file: usize,
    all: &'a [(usize, T)],
) -> Vec<(usize, &'a T)> {
    let refs: Vec<&(usize, T)> = all.iter().collect();
    pick_by_scope(program, file, &refs, |(f, _)| *f)
        .into_iter()
        .map(|(f, v)| (*f, v))
        .collect()
}

pub(crate) fn pick_scoped_calls<'a>(
    program: &'a Program,
    file: usize,
    def: &FnDef,
) -> Vec<&'a CallSite> {
    let Some(all) = program.calls.get(&def.name) else {
        return Vec::new();
    };
    let arity = def.params.len();
    let matching: Vec<&CallSite> = all.iter().filter(|c| c.args.len() == arity).collect();
    let pool: Vec<&CallSite> = if matching.is_empty() {
        all.iter().collect()
    } else {
        matching
    };
    pick_by_scope(program, file, &pool, |c| c.file)
}

pub(crate) fn pat_binds(pat: &Pat, name: &str) -> bool {
    match pat {
        Pat::Ident(i) => i.ident == name,
        Pat::Reference(r) => pat_binds(&r.pat, name),
        Pat::Type(t) => pat_binds(&t.pat, name),
        Pat::Tuple(t) => t.elems.iter().any(|p| pat_binds(p, name)),
        Pat::Slice(s) => s.elems.iter().any(|p| pat_binds(p, name)),
        Pat::TupleStruct(ts) => ts.elems.iter().any(|p| pat_binds(p, name)),
        _ => false,
    }
}

pub(crate) fn destructure_pat(pat: &Pat, name: &str, vals: Vec<Val>) -> Vec<Val> {
    if pat_name(pat).as_deref() == Some(name) {
        return vals;
    }
    let idx = match pat {
        Pat::Reference(r) => return destructure_pat(&r.pat, name, vals),
        Pat::Type(t) => return destructure_pat(&t.pat, name, vals),
        Pat::Tuple(t) => t.elems.iter().position(|p| pat_binds(p, name)),
        Pat::Slice(s) => s.elems.iter().position(|p| pat_binds(p, name)),
        _ => None,
    };
    let Some(idx) = idx else { return vals };
    vals.into_iter()
        .flat_map(|v| match v {
            Val::Tuple(mut items) if idx < items.len() => vec![items.swap_remove(idx)],
            Val::List(mut items) if idx < items.len() => items.swap_remove(idx),
            _ => vec![Val::Unresolved("destructure".into())],
        })
        .collect()
}

pub(crate) fn expand_for_items(pat: &Pat, name: &str, coll: Vec<Val>) -> Vec<Val> {
    let mut out = Vec::new();
    for val in coll {
        match val {
            Val::List(items) => out.extend(
                items
                    .into_iter()
                    .flat_map(|item| destructure_pat(pat, name, item)),
            ),
            _ => out.push(Val::Unresolved("for-coll".into())),
        }
    }
    out.truncate(MAX_VARIANTS);
    out
}

pub(crate) fn collect_strings(val: &Val, out: &mut Vec<String>) {
    match val {
        Val::Str(text, _) => out.push(text.clone()),
        Val::Tuple(items) => items.iter().for_each(|v| collect_strings(v, out)),
        Val::List(items) => items.iter().flatten().for_each(|v| collect_strings(v, out)),
        Val::Unresolved(_) => (),
    }
}
