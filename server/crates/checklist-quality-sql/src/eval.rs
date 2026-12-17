use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use syn::{Block, Expr, ExprCall, ExprMethodCall, Member, Stmt};

use crate::eval_pat::{collect_strings, eval_lit, is_diverging, pick_scoped};
use crate::format::{MAX_VARIANTS, Val, product};
use crate::index::{FnDef, Program, ScopeFrame, SqlSite};
use crate::macros::{ev_macro, resolve_include_path};

const PASSTHROUGH: &[&str] = &[
    "as_str",
    "to_string",
    "to_owned",
    "into",
    "clone",
    "as_ref",
    "as_bytes",
    "trim",
    "trim_end",
    "trim_start",
    "copied",
    "iter",
    "into_iter",
    "to_vec",
    "cloned",
    "as_deref",
    "flatten",
    "unwrap",
    "unwrap_or",
    "ok_or",
    "ok_or_else",
];
const WRAPPERS: &[&str] = &[
    "AssertSqlSafe",
    "Some",
    "Ok",
    "Borrowed",
    "Owned",
    "from",
    "new",
];

#[derive(Clone)]
pub(crate) struct Ctx {
    pub(crate) file: usize,
    pub(crate) fn_def: Option<Rc<FnDef>>,
    pub(crate) scopes: Vec<ScopeFrame>,
    pub(crate) param_env: BTreeMap<String, Vec<Val>>,
}

impl Ctx {
    pub(crate) fn at_file(file: usize) -> Self {
        Self {
            file,
            fn_def: None,
            scopes: Vec::new(),
            param_env: BTreeMap::new(),
        }
    }
}

pub(crate) struct Evaluator<'a> {
    pub(crate) program: &'a Program,
    pub(crate) param_memo: BTreeMap<(usize, usize, usize), Vec<Val>>,
    pub(crate) active: BTreeSet<(usize, usize, usize)>,
}

impl<'a> Evaluator<'a> {
    pub(crate) fn new(program: &'a Program) -> Self {
        Self {
            program,
            param_memo: BTreeMap::new(),
            active: BTreeSet::new(),
        }
    }

    pub(crate) fn eval_site(&mut self, site: &SqlSite) -> Vec<Val> {
        let ctx = Ctx {
            file: site.file,
            fn_def: site.fn_def.clone(),
            scopes: site.scopes.clone(),
            param_env: BTreeMap::new(),
        };
        let vals = self.ev(&site.arg, &ctx, 0);
        if !site.is_query_file {
            return vals;
        }
        let base = format!("server/crates/{}", self.program.files[site.file].crate_name);
        vals.into_iter()
            .map(|v| resolve_include_path(self.program, &base, v))
            .collect()
    }

    pub(crate) fn eval_variants(&mut self, file: usize, block: &Block) -> Vec<String> {
        let mut out = Vec::new();
        for val in self.ev_block(block, &Ctx::at_file(file), 0) {
            collect_strings(&val, &mut out);
        }
        out
    }

    pub(crate) fn ev(&mut self, expr: &Expr, ctx: &Ctx, depth: usize) -> Vec<Val> {
        if depth > 14 {
            return vec![Val::Unresolved("depth".into())];
        }
        if let Some(inner) = unwrap_expr(expr) {
            return self.ev(inner, ctx, depth + 1);
        }
        match expr {
            Expr::Lit(l) => eval_lit(&l.lit),
            Expr::Unsafe(b) => self.ev_block(&b.block, ctx, depth + 1),
            Expr::Block(b) => self.ev_block(&b.block, ctx, depth + 1),
            other => self.ev_compound(other, ctx, depth),
        }
    }

    fn ev_compound(&mut self, expr: &Expr, ctx: &Ctx, depth: usize) -> Vec<Val> {
        match expr {
            Expr::Tuple(t) => self.ev_tuple(t, ctx, depth),
            Expr::Array(a) => vec![Val::List(
                a.elems.iter().map(|e| self.ev(e, ctx, depth + 1)).collect(),
            )],
            Expr::If(b) => self.ev_if(b, ctx, depth),
            Expr::Match(b) => self.ev_match(b, ctx, depth),
            Expr::Macro(m) => ev_macro(self, &m.mac, ctx, depth),
            Expr::Path(p) => self.ev_path(p, ctx, depth),
            Expr::Call(c) => self.ev_call(c, ctx, depth),
            Expr::MethodCall(c) => self.ev_method(c, ctx, depth),
            Expr::Field(f) => self.ev_field(f, ctx, depth),
            _ => vec![Val::Unresolved("expr".into())],
        }
    }

    fn ev_block(&mut self, block: &Block, ctx: &Ctx, depth: usize) -> Vec<Val> {
        self.ev_statements(&block.stmts.as_slice().into(), ctx, depth)
    }

    fn ev_statements(&mut self, stmts: &Rc<[Stmt]>, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let Some((Stmt::Expr(expr, None), prefix)) = stmts.split_last() else {
            return vec![Val::Unresolved("block".into())];
        };
        let mut next = ctx.clone();
        next.scopes
            .push(ScopeFrame::Block(Rc::clone(stmts), prefix.len()));
        self.ev(expr, &next, depth + 1)
    }

    fn ev_tuple(&mut self, tuple: &syn::ExprTuple, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let parts: Vec<_> = tuple
            .elems
            .iter()
            .map(|e| self.ev(e, ctx, depth + 1))
            .collect();
        product(&parts).into_iter().map(Val::Tuple).collect()
    }

    fn ev_if(&mut self, branch: &syn::ExprIf, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let mut out = self.ev_block(&branch.then_branch, ctx, depth + 1);
        if let Some((_, else_expr)) = &branch.else_branch
            && !is_diverging(else_expr)
        {
            out.extend(self.ev(else_expr, ctx, depth + 1));
        }
        out.truncate(MAX_VARIANTS);
        out
    }

    fn ev_match(&mut self, branch: &syn::ExprMatch, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let mut out = Vec::new();
        for arm in branch.arms.iter().filter(|a| !is_diverging(&a.body)) {
            out.extend(self.ev(&arm.body, ctx, depth + 1));
        }
        out.truncate(MAX_VARIANTS);
        if out.is_empty() {
            vec![Val::Unresolved("match".into())]
        } else {
            out
        }
    }

    fn ev_path(&mut self, path: &syn::ExprPath, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let Some(name) = path.path.segments.last().map(|s| s.ident.to_string()) else {
            return vec![Val::Unresolved("path".into())];
        };
        if path.path.segments.len() == 1 {
            self.ev_ident(&name, ctx, depth)
        } else {
            self.ev_const(&name, ctx.file, depth)
        }
    }

    pub(crate) fn ev_ident(&mut self, name: &str, ctx: &Ctx, depth: usize) -> Vec<Val> {
        if let Some(vals) = self.find_local(name, ctx, depth) {
            return vals;
        }
        if let Some(bound) = ctx.param_env.get(name) {
            return bound.clone();
        }
        if let Some(def) = &ctx.fn_def
            && let Some(idx) = def.params.iter().position(|p| p == name)
        {
            return self.resolve_param(ctx.file, def, idx, depth);
        }
        self.ev_const(name, ctx.file, depth)
    }

    fn ev_const(&mut self, name: &str, file: usize, depth: usize) -> Vec<Val> {
        let Some(cands) = self.program.consts.get(name) else {
            return vec![Val::Unresolved(format!("ident:{name}"))];
        };
        let mut out = Vec::new();
        for (def_file, expr) in pick_scoped(self.program, file, cands).into_iter().take(4) {
            out.extend(self.ev(expr, &Ctx::at_file(def_file), depth + 1));
        }
        out.truncate(MAX_VARIANTS);
        out
    }

    fn ev_call(&mut self, call: &ExprCall, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let Expr::Path(path) = call.func.as_ref() else {
            return vec![Val::Unresolved("call".into())];
        };
        let Some(name) = path.path.segments.last().map(|s| s.ident.to_string()) else {
            return vec![Val::Unresolved("call".into())];
        };
        if WRAPPERS.contains(&name.as_str())
            && let Some(first) = call.args.first()
        {
            return self.ev(first, ctx, depth + 1);
        }
        self.ev_fn_body(&name, false, ctx.file, depth)
    }

    fn ev_method(&mut self, call: &ExprMethodCall, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let method = call.method.to_string();
        if PASSTHROUGH.contains(&method.as_str()) {
            return self.ev(&call.receiver, ctx, depth + 1);
        }
        if matches!(method.as_str(), "replace" | "replacen") && call.args.len() >= 2 {
            return self.ev_replace(call, ctx, depth);
        }
        if matches!(
            method.as_str(),
            "get_or_init" | "then" | "and_then" | "or_else"
        ) && let Some(Expr::Closure(c)) = call.args.first()
        {
            return self.ev(&c.body, ctx, depth + 1);
        }
        self.ev_fn_body(&method, true, ctx.file, depth)
    }

    fn ev_replace(&mut self, call: &ExprMethodCall, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let base = self.ev(&call.receiver, ctx, depth + 1);
        let from = self.ev(&call.args[0], ctx, depth + 1);
        let to = self.ev(&call.args[1], ctx, depth + 1);
        product(&[base, from, to])
            .into_iter()
            .take(MAX_VARIANTS)
            .map(|c| match (c[0].as_str(), c[1].as_str(), c[2].as_str()) {
                (Some(s), Some(a), Some(b)) => Val::str_val(s.replace(a, b)),
                _ => Val::Unresolved("replace".into()),
            })
            .collect()
    }

    fn ev_field(&mut self, field: &syn::ExprField, ctx: &Ctx, depth: usize) -> Vec<Val> {
        let Member::Unnamed(idx) = &field.member else {
            return vec![Val::Unresolved("field".into())];
        };
        let i = idx.index as usize;
        self.ev(&field.base, ctx, depth + 1)
            .into_iter()
            .map(|v| match v {
                Val::Tuple(mut items) if i < items.len() => items.swap_remove(i),
                _ => Val::Unresolved("field".into()),
            })
            .collect()
    }

    fn ev_fn_body(&mut self, name: &str, prefer_self: bool, file: usize, depth: usize) -> Vec<Val> {
        let Some(all) = self.program.fns.get(name) else {
            return vec![Val::Unresolved(format!("call:{name}"))];
        };
        let scoped = pick_scoped(self.program, file, all);
        let methods: Vec<_> = scoped.iter().copied().filter(|(_, d)| d.has_self).collect();
        let chosen = if prefer_self && !methods.is_empty() {
            methods
        } else {
            scoped
        };
        let mut out = Vec::new();
        for (def_file, def) in chosen.into_iter().take(3) {
            let fn_ctx = Ctx {
                file: def_file,
                fn_def: Some(Rc::clone(def)),
                scopes: Vec::new(),
                param_env: BTreeMap::new(),
            };
            out.extend(self.ev_statements(&def.body, &fn_ctx, depth + 1));
        }
        out.truncate(MAX_VARIANTS);
        out
    }
}

fn unwrap_expr(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Paren(x) => Some(&x.expr),
        Expr::Group(x) => Some(&x.expr),
        Expr::Reference(x) => Some(&x.expr),
        Expr::Try(x) => Some(&x.expr),
        Expr::Unary(x) => Some(&x.expr),
        _ => None,
    }
}
