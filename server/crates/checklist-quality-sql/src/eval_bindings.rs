use std::collections::BTreeMap;

use syn::{Expr, Stmt};

use crate::eval::{Ctx, Evaluator};
use crate::eval_pat::{destructure_pat, expand_for_items, pat_binds, pick_scoped_calls};
use crate::format::{MAX_VARIANTS, Val};
use crate::index::{CallSite, FnDef, ScopeFrame};

impl Evaluator<'_> {
    pub(crate) fn find_local(&mut self, name: &str, ctx: &Ctx, depth: usize) -> Option<Vec<Val>> {
        (0..ctx.scopes.len())
            .rev()
            .find_map(|fi| self.find_in_frame(name, ctx, fi, depth))
    }

    fn find_in_frame(
        &mut self,
        name: &str,
        ctx: &Ctx,
        fi: usize,
        depth: usize,
    ) -> Option<Vec<Val>> {
        match &ctx.scopes[fi] {
            ScopeFrame::Block(stmts, pos) => self.find_let(name, (stmts, *pos), ctx, (fi, depth)),
            ScopeFrame::ForLoop(pair) if pat_binds(&pair.0, name) => {
                let coll = self.ev(&pair.1, &parent_ctx(ctx, fi), depth + 1);
                Some(expand_for_items(&pair.0, name, coll))
            }
            ScopeFrame::IfLet(pair) if pat_binds(&pair.0, name) => {
                let raw = self.ev(&pair.1, &parent_ctx(ctx, fi), depth + 1);
                Some(destructure_pat(&pair.0, name, raw))
            }
            ScopeFrame::ForLoop(_) | ScopeFrame::IfLet(_) => None,
        }
    }

    fn find_let(
        &mut self,
        name: &str,
        block: (&[Stmt], usize),
        ctx: &Ctx,
        frame: (usize, usize),
    ) -> Option<Vec<Val>> {
        let (stmts, pos) = block;
        let (fi, depth) = frame;
        let (idx, local) = (0..pos)
            .rev()
            .filter_map(|i| match &stmts[i] {
                Stmt::Local(local) if pat_binds(&local.pat, name) => Some((i, local)),
                _ => None,
            })
            .next()?;
        let Some(init) = &local.init else {
            return Some(vec![Val::Unresolved("decl-only".into())]);
        };
        let mut init_ctx = parent_ctx(ctx, fi);
        init_ctx.scopes.push(ScopeFrame::Block(stmts.to_vec(), idx));
        let vals = destructure_pat(&local.pat, name, self.ev(&init.expr, &init_ctx, depth + 1));
        Some(self.accumulate(name, &stmts[idx + 1..pos], ctx, vals, depth))
    }

    pub(crate) fn resolve_param(
        &mut self,
        file: usize,
        def: &FnDef,
        idx: usize,
        depth: usize,
    ) -> Vec<Val> {
        let key = (file, def.line, idx);
        if let Some(cached) = self.param_memo.get(&key) {
            return cached.clone();
        }
        if !self.active.insert(key) || depth > 10 {
            return vec![Val::Unresolved("param-cycle".into())];
        }
        let all = self
            .program
            .calls
            .get(&def.name)
            .cloned()
            .unwrap_or_default();
        let calls = pick_scoped_calls(self.program, file, &all, def.params.len());
        let mut out = self.eval_call_args(calls, idx, depth);
        self.active.remove(&key);
        out.truncate(MAX_VARIANTS * 2);
        if out.is_empty() {
            out.push(Val::Unresolved(format!("param:{}.{idx}", def.name)));
        }
        self.param_memo.insert(key, out.clone());
        out
    }

    fn eval_call_args(&mut self, calls: Vec<CallSite>, idx: usize, depth: usize) -> Vec<Val> {
        let mut out = Vec::new();
        for call in calls {
            out.extend(self.eval_single_arg(call, idx, depth));
        }
        out
    }

    fn eval_single_arg(&mut self, call: CallSite, idx: usize, depth: usize) -> Vec<Val> {
        let Some(arg) = call.args.get(idx) else {
            return Vec::new();
        };
        if let Some(paired) = self.try_paired_caller(arg, &call, depth) {
            return paired;
        }
        let caller = Ctx {
            file: call.file,
            fn_def: call.fn_def,
            scopes: call.scopes,
            param_env: BTreeMap::new(),
        };
        self.ev(arg, &caller, depth + 1)
    }

    fn try_paired_caller(&mut self, arg: &Expr, call: &CallSite, depth: usize) -> Option<Vec<Val>> {
        let def = call.fn_def.as_ref()?;
        if def.params.len() <= 1 || depth >= 8 {
            return None;
        }
        let outer = self
            .program
            .calls
            .get(&def.name)
            .cloned()
            .unwrap_or_default();
        let scoped = pick_scoped_calls(self.program, call.file, &outer, def.params.len());
        (scoped.len() > 1).then(|| self.eval_paired_caller(arg, call, def, scoped, depth))
    }

    fn eval_paired_caller(
        &mut self,
        arg: &Expr,
        call: &CallSite,
        def: &FnDef,
        outer_calls: Vec<CallSite>,
        depth: usize,
    ) -> Vec<Val> {
        let mut out = Vec::new();
        for outer in outer_calls {
            let param_env = bind_outer_params(self, def, &outer, depth);
            let caller = Ctx {
                file: call.file,
                fn_def: call.fn_def.clone(),
                scopes: call.scopes.clone(),
                param_env,
            };
            out.extend(self.ev(arg, &caller, depth + 1));
        }
        out
    }
}

fn bind_outer_params(
    eval: &mut Evaluator<'_>,
    def: &FnDef,
    outer: &CallSite,
    depth: usize,
) -> BTreeMap<String, Vec<Val>> {
    let outer_ctx = Ctx {
        file: outer.file,
        fn_def: outer.fn_def.clone(),
        scopes: outer.scopes.clone(),
        param_env: BTreeMap::new(),
    };
    let mut env = BTreeMap::new();
    for (param, expr) in def.params.iter().zip(&outer.args) {
        let vals = eval.ev(expr, &outer_ctx, depth + 1);
        if vals.iter().all(|v| v.as_str().is_some()) {
            env.insert(param.clone(), vals);
        }
    }
    env
}

fn parent_ctx(ctx: &Ctx, fi: usize) -> Ctx {
    Ctx {
        file: ctx.file,
        fn_def: ctx.fn_def.clone(),
        scopes: ctx.scopes[..fi].to_vec(),
        param_env: ctx.param_env.clone(),
    }
}
