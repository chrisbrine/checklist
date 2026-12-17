use std::collections::BTreeMap;

use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Block, Expr, ImplItem, Item, Macro, Stmt, Token};

use crate::SourceFile;
use crate::index_helpers::{
    SqlxImports, bare_sqlx_imports, classify_call, classify_macro, crate_of, fn_def, has_test_attr,
    is_excluded_file, parse_macro_rules,
};
pub(crate) use crate::index_types::{
    CallSite, FnDef, MacroArm, ParsedFile, Program, ScopeFrame, SqlSite,
};

impl Program {
    pub(crate) fn build(files: &[SourceFile<'_>]) -> Self {
        let mut program = Self {
            files: Vec::new(),
            sql_files: BTreeMap::new(),
            consts: BTreeMap::new(),
            fns: BTreeMap::new(),
            macros: BTreeMap::new(),
            calls: BTreeMap::new(),
            sites: Vec::new(),
            parse_errors: Vec::new(),
        };
        for file in files.iter().filter(|f| f.path.starts_with("server/")) {
            program.add_file(file);
        }
        program
    }

    fn add_file(&mut self, file: &SourceFile<'_>) {
        if file.path.ends_with(".sql") {
            self.sql_files
                .insert(file.path.to_owned(), file.text.to_owned());
            return;
        }
        if !file.path.ends_with(".rs") || is_excluded_file(file.path, file.test_only) {
            return;
        }
        let Ok(syntax) = syn::parse_file(file.text) else {
            self.parse_errors
                .push((file.path.to_owned(), 1, "syn-parse-error".into()));
            return;
        };
        let imports = bare_sqlx_imports(&syntax);
        let file_idx = self.files.len();
        self.files.push(ParsedFile {
            path: file.path.to_owned(),
            crate_name: crate_of(file.path),
            sql_variants: None,
        });
        FileCollector::new(self, file_idx, imports).visit_file(&syntax);
    }
}

pub(crate) struct FileCollector<'a> {
    program: &'a mut Program,
    file: usize,
    pub(crate) imports: SqlxImports,
    in_test: bool,
    current_fn: Option<FnDef>,
    scopes: Vec<ScopeFrame>,
}

impl<'a> FileCollector<'a> {
    fn new(program: &'a mut Program, file: usize, imports: SqlxImports) -> Self {
        Self {
            program,
            file,
            imports,
            in_test: false,
            current_fn: None,
            scopes: Vec::new(),
        }
    }

    fn record_const(&mut self, attrs: &[Attribute], ident: &syn::Ident, expr: &Expr) {
        if !self.in_test && !has_test_attr(attrs) {
            self.program
                .consts
                .entry(ident.to_string())
                .or_default()
                .push((self.file, expr.clone()));
        }
    }

    fn record_fn(&mut self, attrs: &[Attribute], sig: &syn::Signature, body: &Block) {
        let was_test = self.in_test;
        self.in_test |= has_test_attr(attrs);
        let name = sig.ident.to_string();
        if self.in_test {
            self.record_test_fn(&name, body);
            self.in_test = was_test;
            return;
        }
        let def = fn_def(sig, body);
        self.program
            .fns
            .entry(name)
            .or_default()
            .push((self.file, def.clone()));
        let prev_fn = self.current_fn.replace(def);
        let prev_scopes = std::mem::take(&mut self.scopes);
        self.visit_block(body);
        self.current_fn = prev_fn;
        self.scopes = prev_scopes;
        self.in_test = was_test;
    }

    fn record_test_fn(&mut self, name: &str, body: &Block) {
        if name == "sql_variants" {
            self.program.files[self.file].sql_variants = Some(body.clone());
        }
    }

    fn record_call_path(&mut self, node: &syn::ExprCall, path: &syn::ExprPath) {
        let segs: Vec<String> = path
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if let Some(last) = segs.last() {
            self.push_call(last.clone(), &node.args);
        }
        if let Some((kind, is_builder)) = classify_call(&segs, &self.imports)
            && let Some(arg) = node.args.first()
        {
            self.record_site(node.span().start().line, kind, arg.clone(), is_builder);
        }
    }

    fn push_call(&mut self, name: String, args: &Punctuated<Expr, Token![,]>) {
        self.program.calls.entry(name).or_default().push(CallSite {
            file: self.file,
            args: args.iter().cloned().collect(),
            fn_def: self.current_fn.clone(),
            scopes: self.scopes.clone(),
        });
    }

    pub(crate) fn record_site(&mut self, line: usize, kind: String, arg: Expr, is_builder: bool) {
        let is_query_file = kind.starts_with("query_file");
        self.program.sites.push(SqlSite {
            file: self.file,
            line,
            kind,
            fn_name: self.current_fn.as_ref().map(|d| d.name.clone()),
            arg,
            fn_def: self.current_fn.clone(),
            scopes: self.scopes.clone(),
            is_builder,
            is_query_file,
        });
    }

    fn visit_macro(&mut self, mac: &Macro) {
        if self.in_test {
            return;
        }
        if let Some((kind, arg)) = classify_macro(mac, &self.imports) {
            self.record_site(mac.span().start().line, kind, arg, false);
            return;
        }
        self.scan_macro_tokens(mac.tokens.clone());
    }
}

impl<'ast> Visit<'ast> for FileCollector<'_> {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let was = self.in_test;
        self.in_test |= has_test_attr(&node.attrs);
        visit::visit_item_mod(self, node);
        self.in_test = was;
    }

    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        self.record_const(&node.attrs, &node.ident, &node.expr);
        visit::visit_item_const(self, node);
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        self.record_const(&node.attrs, &node.ident, &node.expr);
        visit::visit_item_static(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.record_fn(&node.attrs, &node.sig, &node.block);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let was = self.in_test;
        self.in_test |= has_test_attr(&node.attrs);
        for item in &node.items {
            match item {
                ImplItem::Fn(f) => self.record_fn(&f.attrs, &f.sig, &f.block),
                ImplItem::Const(c) => self.record_const(&c.attrs, &c.ident, &c.expr),
                _ => visit::visit_impl_item(self, item),
            }
        }
        self.in_test = was;
    }

    fn visit_item_macro(&mut self, node: &'ast syn::ItemMacro) {
        if !self.in_test
            && !has_test_attr(&node.attrs)
            && node.mac.path.is_ident("macro_rules")
            && let Some(ident) = &node.ident
        {
            let arms = parse_macro_rules(node.mac.tokens.clone());
            self.program
                .macros
                .entry(ident.to_string())
                .or_default()
                .push((self.file, arms));
        }
    }

    fn visit_block(&mut self, node: &'ast Block) {
        if self.in_test {
            return;
        }
        let frame_idx = self.scopes.len();
        self.scopes.push(ScopeFrame::Block(node.stmts.clone(), 0));
        for (idx, stmt) in node.stmts.iter().enumerate() {
            set_frame_pos(&mut self.scopes[frame_idx], idx);
            self.visit_stmt(stmt);
        }
        self.scopes.pop();
    }

    fn visit_expr_if(&mut self, node: &'ast syn::ExprIf) {
        if self.in_test {
            return;
        }
        self.visit_expr(&node.cond);
        if let Expr::Let(let_expr) = node.cond.as_ref() {
            self.scopes.push(ScopeFrame::IfLet(Box::new((
                (*let_expr.pat).clone(),
                (*let_expr.expr).clone(),
            ))));
            self.visit_block(&node.then_branch);
            self.scopes.pop();
        } else {
            self.visit_block(&node.then_branch);
        }
        if let Some((_, else_branch)) = &node.else_branch {
            self.visit_expr(else_branch);
        }
    }

    fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
        if self.in_test {
            return;
        }
        self.visit_expr(&node.expr);
        self.scopes.push(ScopeFrame::ForLoop(Box::new((
            (*node.pat).clone(),
            (*node.expr).clone(),
        ))));
        self.visit_block(&node.body);
        self.scopes.pop();
    }

    fn visit_stmt(&mut self, node: &'ast Stmt) {
        if let Stmt::Item(Item::Const(c)) = node {
            self.record_const(&c.attrs, &c.ident, &c.expr);
        }
        visit::visit_stmt(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if self.in_test {
            return;
        }
        if let Expr::Path(path) = node.func.as_ref() {
            self.record_call_path(node, path);
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if self.in_test {
            return;
        }
        self.push_call(node.method.to_string(), &node.args);
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_macro(&mut self, node: &'ast syn::ExprMacro) {
        self.visit_macro(&node.mac);
        visit::visit_expr_macro(self, node);
    }

    fn visit_stmt_macro(&mut self, node: &'ast syn::StmtMacro) {
        self.visit_macro(&node.mac);
        visit::visit_stmt_macro(self, node);
    }
}

fn set_frame_pos(frame: &mut ScopeFrame, idx: usize) {
    if let ScopeFrame::Block(_, pos) = frame {
        *pos = idx;
    }
}
