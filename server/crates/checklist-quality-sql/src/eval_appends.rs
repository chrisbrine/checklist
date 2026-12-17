use syn::{Expr, Macro, Stmt};

use crate::eval::{Ctx, Evaluator};
use crate::eval_mutate::{
    expr_mutates_local, is_write_macro, stmt_mutates_local, tokens_mutate_local,
};
use crate::eval_pat::{apply_append_step, path_is};
use crate::format::Val;
use crate::macros::{eval_format_args, parse_args};

struct AppendState<'a> {
    name: &'a str,
    ctx: &'a Ctx,
    depth: usize,
    optional: bool,
    out: Vec<(bool, Vec<Val>)>,
}

impl Evaluator<'_> {
    pub(crate) fn accumulate(
        &mut self,
        name: &str,
        between: &[Stmt],
        ctx: &Ctx,
        mut vals: Vec<Val>,
        depth: usize,
    ) -> Vec<Val> {
        let mut st = AppendState {
            name,
            ctx,
            depth,
            optional: false,
            out: Vec::new(),
        };
        let collected = between
            .iter()
            .try_for_each(|stmt| self.collect_appends(stmt, &mut st));
        if let Err(reason) = collected {
            return vec![Val::Unresolved(reason)];
        }
        for (optional, chunks) in st.out {
            vals = apply_append_step(&vals, optional, &chunks);
        }
        vals
    }

    fn collect_appends(&mut self, stmt: &Stmt, st: &mut AppendState<'_>) -> Result<(), String> {
        match stmt {
            Stmt::Expr(expr, _) => self.collect_expr_appends(expr, st),
            Stmt::Macro(m) if is_write_macro(&m.mac) => self.push_write_macro(&m.mac, st),
            Stmt::Local(_) | Stmt::Macro(_) if stmt_mutates_local(stmt, st.name) => {
                Err("mutate-stmt".into())
            }
            _ => Ok(()),
        }
    }

    fn collect_expr_appends(
        &mut self,
        expr: &Expr,
        st: &mut AppendState<'_>,
    ) -> Result<(), String> {
        match expr {
            Expr::MethodCall(c)
                if path_is(&c.receiver, st.name)
                    && matches!(c.method.to_string().as_str(), "push_str" | "push") =>
            {
                self.push_first_arg(c, st)
            }
            Expr::Binary(b)
                if matches!(b.op, syn::BinOp::AddAssign(_)) && path_is(&b.left, st.name) =>
            {
                self.push_add_assign(&b.right, st)
            }
            Expr::Macro(m) if is_write_macro(&m.mac) => self.push_write_macro(&m.mac, st),
            Expr::If(branch) => self.collect_if_appends(branch, st),
            _ if expr_mutates_local(expr, st.name) => Err("mutate-unhandled".into()),
            _ => Ok(()),
        }
    }

    fn push_add_assign(&mut self, rhs: &Expr, st: &mut AppendState<'_>) -> Result<(), String> {
        if expr_mutates_local(rhs, st.name) {
            return Err("mutate-rhs".into());
        }
        let val = self.ev(rhs, st.ctx, st.depth + 1);
        st.out.push((st.optional, val));
        Ok(())
    }

    fn push_first_arg(
        &mut self,
        call: &syn::ExprMethodCall,
        st: &mut AppendState<'_>,
    ) -> Result<(), String> {
        if call.args.iter().any(|arg| expr_mutates_local(arg, st.name)) {
            return Err("mutate-arg".into());
        }
        let Some(arg) = call.args.first() else {
            return Err("mutate-empty-push".into());
        };
        let val = self.ev(arg, st.ctx, st.depth + 1);
        st.out.push((st.optional, val));
        Ok(())
    }

    fn push_write_macro(&mut self, mac: &Macro, st: &mut AppendState<'_>) -> Result<(), String> {
        let args = parse_args(mac.tokens.clone());
        if !args.first().is_some_and(|a| path_is(a, st.name)) {
            return (!tokens_mutate_local(mac.tokens.clone(), st.name))
                .then_some(())
                .ok_or_else(|| "mutate-write".into());
        }
        if args.len() < 2 || args[1..].iter().any(|a| expr_mutates_local(a, st.name)) {
            return Err("mutate-write".into());
        }
        let val = eval_format_args(self, &args[1..], st.ctx, st.depth);
        st.out.push((st.optional, val));
        Ok(())
    }

    fn collect_if_appends(
        &mut self,
        branch: &syn::ExprIf,
        st: &mut AppendState<'_>,
    ) -> Result<(), String> {
        if expr_mutates_local(&branch.cond, st.name) {
            return Err("mutate-if-cond".into());
        }
        if let Some((_, else_branch)) = &branch.else_branch
            && expr_mutates_local(else_branch, st.name)
        {
            return Err("mutate-else".into());
        }
        let prev = st.optional;
        st.optional = true;
        let res = branch
            .then_branch
            .stmts
            .iter()
            .try_for_each(|inner| self.collect_appends(inner, st));
        st.optional = prev;
        res
    }
}
