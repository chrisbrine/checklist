use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Macro, Stmt};

use crate::eval_pat::path_is;
use crate::macros::parse_args;

const READ_ONLY_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "as_str",
    "as_bytes",
    "chars",
    "bytes",
    "contains",
    "starts_with",
    "ends_with",
    "clone",
    "to_string",
    "to_owned",
    "as_ref",
    "trim",
    "trim_start",
    "trim_end",
    "capacity",
];

pub(crate) fn is_write_macro(mac: &Macro) -> bool {
    mac.path
        .segments
        .last()
        .is_some_and(|s| s.ident == "write" || s.ident == "writeln")
}

pub(crate) fn stmt_mutates_local(stmt: &Stmt, name: &str) -> bool {
    let mut finder = MutateFinder {
        name,
        mutated: false,
    };
    finder.visit_stmt(stmt);
    finder.mutated
}

pub(crate) fn expr_mutates_local(expr: &Expr, name: &str) -> bool {
    let mut finder = MutateFinder {
        name,
        mutated: false,
    };
    finder.visit_expr(expr);
    finder.mutated
}

pub(crate) fn tokens_mutate_local(tokens: TokenStream, name: &str) -> bool {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    scan_tokens_mutate(&trees, name)
}

struct MutateFinder<'a> {
    name: &'a str,
    mutated: bool,
}

impl MutateFinder<'_> {
    fn visit_macro_tokens(&mut self, mac: &Macro) {
        let args = parse_args(mac.tokens.clone());
        if is_write_macro(mac) && args.first().is_some_and(|a| path_is(a, self.name)) {
            self.mutated = true;
            return;
        }
        for arg in &args {
            self.visit_expr(arg);
        }
        if !self.mutated && tokens_mutate_local(mac.tokens.clone(), self.name) {
            self.mutated = true;
        }
    }
}

impl<'ast> Visit<'ast> for MutateFinder<'_> {
    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        if assign_target_is(&node.left, self.name) {
            self.mutated = true;
            return;
        }
        visit::visit_expr_assign(self, node);
    }

    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        if is_assign_op(&node.op) && assign_target_is(&node.left, self.name) {
            self.mutated = true;
            return;
        }
        visit::visit_expr_binary(self, node);
    }

    fn visit_expr_reference(&mut self, node: &'ast syn::ExprReference) {
        if node.mutability.is_some() && assign_target_is(&node.expr, self.name) {
            self.mutated = true;
            return;
        }
        visit::visit_expr_reference(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let method = node.method.to_string();
        if assign_target_is(&node.receiver, self.name)
            && !READ_ONLY_METHODS.contains(&method.as_str())
        {
            self.mutated = true;
            return;
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_macro(&mut self, node: &'ast syn::ExprMacro) {
        self.visit_macro_tokens(&node.mac);
    }

    fn visit_stmt_macro(&mut self, node: &'ast syn::StmtMacro) {
        self.visit_macro_tokens(&node.mac);
    }
}

fn assign_target_is(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Path(p) => p.path.is_ident(name),
        Expr::Paren(p) => assign_target_is(&p.expr, name),
        Expr::Group(g) => assign_target_is(&g.expr, name),
        Expr::Reference(r) => assign_target_is(&r.expr, name),
        Expr::Unary(u) => assign_target_is(&u.expr, name),
        Expr::Field(f) => assign_target_is(&f.base, name),
        Expr::Index(i) => assign_target_is(&i.expr, name),
        _ => false,
    }
}

fn is_assign_op(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    )
}

fn scan_tokens_mutate(trees: &[TokenTree], name: &str) -> bool {
    trees
        .iter()
        .enumerate()
        .any(|(idx, tree)| tree_mutates_at(trees, idx, tree, name))
}

fn tree_mutates_at(trees: &[TokenTree], idx: usize, tree: &TokenTree, name: &str) -> bool {
    if let TokenTree::Group(g) = tree {
        let inner: Vec<TokenTree> = g.stream().into_iter().collect();
        return scan_tokens_mutate(&inner, name);
    }
    is_mut_borrow_at(trees, idx, name) || is_direct_mutate_at(trees, idx, name)
}

fn is_mut_borrow_at(trees: &[TokenTree], idx: usize, name: &str) -> bool {
    let (Some(TokenTree::Punct(amp)), Some(TokenTree::Ident(kw)), Some(TokenTree::Ident(id))) =
        (trees.get(idx), trees.get(idx + 1), trees.get(idx + 2))
    else {
        return false;
    };
    amp.as_char() == '&' && kw == "mut" && id == name
}

fn is_direct_mutate_at(trees: &[TokenTree], idx: usize, name: &str) -> bool {
    let Some(TokenTree::Ident(id)) = trees.get(idx) else {
        return false;
    };
    if id != name {
        return false;
    }
    match (trees.get(idx + 1), trees.get(idx + 2)) {
        (Some(TokenTree::Punct(p)), _) if p.as_char() == '=' => {
            !matches!(trees.get(idx + 2), Some(TokenTree::Punct(p2)) if p2.as_char() == '=')
        }
        (Some(TokenTree::Punct(p1)), Some(TokenTree::Punct(p2)))
            if p1.as_char() == '+' && p2.as_char() == '=' =>
        {
            true
        }
        (Some(TokenTree::Punct(dot)), Some(TokenTree::Ident(method))) if dot.as_char() == '.' => {
            !READ_ONLY_METHODS.contains(&method.to_string().as_str())
        }
        _ => false,
    }
}
