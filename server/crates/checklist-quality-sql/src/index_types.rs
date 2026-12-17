use std::collections::BTreeMap;
use std::rc::Rc;

use proc_macro2::TokenStream;
use syn::{Block, Expr, Pat, Stmt};

pub(crate) struct Program {
    pub(crate) files: Vec<ParsedFile>,
    pub(crate) sql_files: BTreeMap<String, String>,
    pub(crate) consts: BTreeMap<String, Vec<(usize, Expr)>>,
    pub(crate) fns: BTreeMap<String, Vec<(usize, Rc<FnDef>)>>,
    pub(crate) macros: BTreeMap<String, Vec<(usize, Vec<MacroArm>)>>,
    pub(crate) calls: BTreeMap<String, Vec<CallSite>>,
    pub(crate) sites: Vec<SqlSite>,
    pub(crate) parse_errors: Vec<(String, usize, String)>,
}

pub(crate) struct ParsedFile {
    pub(crate) path: String,
    pub(crate) crate_name: String,
    pub(crate) sql_variants: Option<Block>,
}

pub(crate) struct FnDef {
    pub(crate) name: String,
    pub(crate) line: usize,
    pub(crate) params: Vec<String>,
    pub(crate) has_self: bool,
    pub(crate) body: Rc<[Stmt]>,
}

#[derive(Clone)]
pub(crate) struct MacroArm {
    pub(crate) prefix: Option<String>,
    pub(crate) params: Vec<String>,
    pub(crate) body: TokenStream,
}

// Calls share immutable syntax. Only the statement position varies within a block.
#[derive(Clone)]
pub(crate) enum ScopeFrame {
    Block(Rc<[Stmt]>, usize),
    ForLoop(Rc<(Pat, Expr)>),
    IfLet(Rc<(Pat, Expr)>),
}

pub(crate) struct CallSite {
    pub(crate) file: usize,
    pub(crate) args: Vec<Expr>,
    pub(crate) fn_def: Option<Rc<FnDef>>,
    pub(crate) scopes: Vec<ScopeFrame>,
}

pub(crate) struct SqlSite {
    pub(crate) file: usize,
    pub(crate) line: usize,
    pub(crate) kind: String,
    pub(crate) fn_name: Option<String>,
    pub(crate) arg: Expr,
    pub(crate) fn_def: Option<Rc<FnDef>>,
    pub(crate) scopes: Vec<ScopeFrame>,
    pub(crate) is_builder: bool,
    pub(crate) is_query_file: bool,
}
