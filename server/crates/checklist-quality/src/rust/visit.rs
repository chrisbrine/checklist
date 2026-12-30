use std::collections::BTreeMap;

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, ForeignItem, Ident, ImplItem, Item, Member, TraitItem, UseTree, Visibility};

use super::item_info::{ItemInfo, exported_names, ident_name, item_info};
use super::{
    Declaration, Expectation, Location, ModuleLink, Position, Reference, RustFile,
    macro_attributes, modules, symbols,
};
use crate::Finding;

pub(super) struct Analyzer {
    pub(super) result: RustFile,
    scope: String,
    directory: Vec<String>,
    test_only: bool,
    trait_impl: bool,
    serde_fields: bool,
    leaf_attributes: BTreeMap<Position, Location>,
    depth: usize,
}

impl Analyzer {
    pub(super) fn new(path: &str) -> Self {
        Self {
            result: RustFile {
                path: path.into(),
                ..RustFile::default()
            },
            scope: path.into(),
            directory: Vec::new(),
            test_only: false,
            trait_impl: false,
            serde_fields: false,
            leaf_attributes: BTreeMap::new(),
            depth: 0,
        }
    }

    fn within(&mut self, attrs: &[Attribute], span: Span, visit: impl FnOnce(&mut Self)) {
        if attrs.is_empty() {
            return visit(self);
        }
        let was_test_only = self.test_only;
        self.test_only |= symbols::test_only(attrs);
        if self.test_only && !was_test_only {
            let start = attrs
                .first()
                .map_or_else(|| span.start().line, |attr| attr.span().start().line);
            self.result.test_lines.push(start..=span.end().line);
        }
        visit(self);
        self.test_only = was_test_only;
    }

    fn named(&mut self, name: &str, visit: impl FnOnce(&mut Self)) {
        let subject = format!("{}::{name}", self.scope);
        let old_subject = std::mem::replace(&mut self.scope, subject);
        visit(self);
        self.scope = old_subject;
    }

    fn mark_leaf(&mut self, attrs: &[Attribute], span: Span) {
        let leaf = Location::of(span);
        self.leaf_attributes.extend(
            attrs
                .iter()
                .filter(|attr| matches!(attr.style, syn::AttrStyle::Outer))
                .map(|attr| (Location::of(attr.span()).start, leaf)),
        );
    }

    fn item_scope(
        &mut self,
        name: &str,
        attrs: &[Attribute],
        span: Span,
        visit: impl FnOnce(&mut Self),
    ) {
        self.within(attrs, span, |this| this.named(name, visit));
    }

    fn declare_when(
        &mut self,
        should_declare: bool,
        name: &str,
        span: Span,
        public: bool,
        derived_use: bool,
    ) {
        if should_declare {
            self.declare(name, span, public, derived_use);
        }
    }

    fn declare(&mut self, name: &str, span: Span, public: bool, derived_use: bool) {
        self.result.declarations.push(Declaration {
            name: name.into(),
            subject: self.scope.clone(),
            range: Location::of(span),
            public,
            test_only: self.test_only,
            derived_use,
        });
    }

    fn record_suppression(&mut self, attribute: &Attribute) {
        let start = Location::of(attribute.span()).start;
        let leaf = self.leaf_attributes.get(&start).copied();
        let findings = &mut self.result.suppressions;
        let before = findings.len();
        symbols::suppression(
            &self.result.path,
            &self.scope,
            &attribute.meta,
            leaf.is_some(),
            findings,
        );
        if let Some(range) = leaf {
            extend_expectations(&mut self.result.expectations, range, &findings[before..]);
        }
    }

    fn reference(&mut self, ident: &Ident) {
        let position = ident.span().start();
        let reference = Reference {
            point: (position.line, position.column),
            test_only: self.test_only,
        };
        self.result
            .references
            .entry(ident_name(ident))
            .or_default()
            .push(reference);
    }

    fn record_api_types(&mut self, visibility: &Visibility, span: Span, owner: &Ident) {
        if matches!(visibility, Visibility::Public(_)) {
            self.result
                .api_types
                .push((Location::of(span), ident_name(owner)));
        }
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            self.visit_token_tree(token);
        }
    }

    fn visit_token_tree(&mut self, token: TokenTree) {
        match token {
            TokenTree::Ident(ident) => self.reference(&ident),
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                self.block(group.span(), |this| this.tokens(group.stream()));
            }
            TokenTree::Group(group) => self.tokens(group.stream()),
            _ => {}
        }
    }

    fn block(&mut self, span: Span, visit: impl FnOnce(&mut Self)) {
        self.depth += 1;
        self.result.blocks.push((Location::of(span), self.depth));
        visit(self);
        self.depth -= 1;
    }

    fn record_public_struct_fields(&mut self, item: &syn::ItemStruct) {
        for f in item.fields.iter().filter(|f| matches!(f.vis, Visibility::Public(_))) {
            self.record_api_types(&f.vis, f.ty.span(), &item.ident);
        }
    }

    fn visit_inline_module(&mut self, name: String, span: Span, module: &syn::ItemMod) {
        self.directory.push(name);
        self.block(span, |this| visit::visit_item_mod(this, module));
        self.directory.pop();
    }

    fn record_public_use(&mut self, item: &syn::ItemUse) {
        let range = Location::of(item.span());
        for name in exported_names(&item.tree, None) {
            let subject = format!("{}::{name}", self.scope);
            self.result.declarations.push(Declaration { name, subject, range, public: true, test_only: self.test_only, derived_use: false });
        }
    }

    fn record_serde_default(&mut self, attribute: &Attribute, path: syn::Path) {
        for segment in path.segments {
            let mut name = segment.ident;
            name.set_span(attribute.span());
            self.reference(&name);
        }
    }

    fn record_include_macro(&mut self, node: &syn::Macro) {
        let path = modules::include_path(node);
        let name = path.as_deref().map_or_else(String::new, modules::file_stem);
        if path.is_none() { modules::unresolved(&mut self.result, &self.scope, node); }
        self.module_link(name, path, true);
    }

    fn external_module(&mut self, name: String, attrs: &[Attribute]) {
        let paths = attrs.iter().flat_map(|attr| modules::paths(&attr.meta));
        for path in paths {
            self.module_link(name.clone(), Some(path), false);
        }
        if !attrs.iter().any(|attr| attr.path().is_ident("path")) {
            self.module_link(name, None, false);
        }
    }

    fn module_link(&mut self, name: String, explicit: Option<String>, include: bool) {
        self.result.modules.push(ModuleLink {
            name,
            directory: self.directory.clone(),
            explicit,
            include,
            test_only: self.test_only,
        });
    }
}

impl<'ast> Visit<'ast> for Analyzer {
    fn visit_file(&mut self, file: &'ast syn::File) {
        if symbols::test_only(&file.attrs) {
            self.test_only = true;
            self.result.test_lines.push(1..=file.span().end().line);
        }
        visit::visit_file(self, file);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let span = item.span();
        let Some(info) = item_info(item) else {
            visit::visit_item(self, item);
            return;
        };
        if matches!(
            item,
            Item::Const(_) | Item::Enum(_) | Item::Fn(_) | Item::Static(_) | Item::Struct(_)
        ) {
            self.mark_leaf(info.attrs, span);
        }
        let serde_fields = matches!(item, Item::Struct(_) | Item::Enum(_))
            && symbols::has_serde_derive(info.attrs);
        let previous_serde_fields = std::mem::replace(&mut self.serde_fields, serde_fields);
        self.item_scope(&info.name, info.attrs, span, |this| {
            this.declare_when(info.candidate, &info.name, span, info.public, false);
            visit::visit_item(this, item);
        });
        self.serde_fields = previous_serde_fields;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.record_api_types(&item.vis, item.sig.span(), &item.sig.ident);
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.record_api_types(&item.vis, item.sig.span(), &item.sig.ident);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if matches!(item.vis, Visibility::Public(_)) {
            self.record_public_struct_fields(item);
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let name = ident_name(&module.ident);
        if let Some((braces, _)) = &module.content {
            self.visit_inline_module(name, braces.span.join(), module);
        } else {
            self.external_module(name, &module.attrs);
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let old = std::mem::replace(&mut self.trait_impl, item.trait_.is_some());
        self.block(item.brace_token.span.join(), |this| {
            visit::visit_item_impl(this, item)
        });
        self.trait_impl = old;
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.block(item.brace_token.span.join(), |this| {
            visit::visit_item_trait(this, item)
        });
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if matches!(item.vis, Visibility::Public(_)) {
            self.record_public_use(item);
        }
        visit::visit_item_use(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        let info = match item {
            ImplItem::Const(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
            ImplItem::Fn(node) => ItemInfo::named(&node.sig.ident, &node.attrs, Some(&node.vis)),
            ImplItem::Type(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
            _ => return visit::visit_impl_item(self, item),
        };
        let span = item.span();
        self.mark_leaf(info.attrs, span);
        self.item_scope(&info.name, info.attrs, span, |this| {
            this.declare_when(!this.trait_impl, &info.name, span, info.public, false);
            visit::visit_impl_item(this, item);
        });
    }

    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        let (name, attrs) = match item {
            TraitItem::Const(node) => (&node.ident, &node.attrs),
            TraitItem::Fn(node) => (&node.sig.ident, &node.attrs),
            TraitItem::Type(node) => (&node.ident, &node.attrs),
            _ => return visit::visit_trait_item(self, item),
        };
        let span = item.span();
        if matches!(item, TraitItem::Const(_) | TraitItem::Fn(_)) {
            self.mark_leaf(attrs, span);
        }
        self.item_scope(&ident_name(name), attrs, span, |this| {
            visit::visit_trait_item(this, item)
        });
    }

    fn visit_foreign_item(&mut self, item: &'ast ForeignItem) {
        let info = match item {
            ForeignItem::Fn(node) => ItemInfo::named(&node.sig.ident, &node.attrs, Some(&node.vis)),
            ForeignItem::Static(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
            ForeignItem::Type(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
            _ => return visit::visit_foreign_item(self, item),
        };
        let span = item.span();
        if matches!(item, ForeignItem::Fn(_) | ForeignItem::Static(_)) {
            self.mark_leaf(info.attrs, span);
        }
        self.item_scope(&info.name, info.attrs, span, |this| {
            this.declare(&info.name, span, info.public, false);
            visit::visit_foreign_item(this, item);
        });
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        let Some(name) = field.ident.as_ref().map(ident_name) else {
            return visit::visit_field(self, field);
        };
        let span = field.span();
        let public = matches!(field.vis, Visibility::Public(_));
        self.item_scope(&name, &field.attrs, span, |this| {
            this.declare_when(public, &name, span, public, this.serde_fields);
            visit::visit_field(this, field);
        });
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.item_scope(
            &ident_name(&variant.ident),
            &variant.attrs,
            variant.span(),
            |this| {
                visit::visit_variant(this, variant);
            },
        );
    }

    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        self.record_suppression(attribute);
        if attribute.path().is_ident("derive")
            && let syn::Meta::List(list) = &attribute.meta
        {
            self.tokens(list.tokens.clone());
        }
        if let Some(path) = symbols::serde_default(attribute) {
            self.record_serde_default(attribute, path);
        }
    }

    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.reference(&segment.ident);
        visit::visit_path_segment(self, segment);
    }

    fn visit_use_tree(&mut self, tree: &'ast UseTree) {
        match tree {
            UseTree::Path(path) => self.reference(&path.ident),
            UseTree::Name(name) => self.reference(&name.ident),
            UseTree::Rename(rename) => self.reference(&rename.ident),
            _ => {}
        }
        visit::visit_use_tree(self, tree);
    }

    fn visit_expr_method_call(&mut self, method: &'ast syn::ExprMethodCall) {
        self.reference(&method.method);
        visit::visit_expr_method_call(self, method);
    }

    fn visit_member(&mut self, member: &'ast Member) {
        if let Member::Named(ident) = member {
            self.reference(ident);
        }
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if node.path.is_ident("include") {
            self.record_include_macro(node);
        }
        for span in macro_attributes::suppressions(node.tokens.clone()) {
            let point = span.start();
            let subject = format!("{}@{}:{}", self.result.path, point.line, point.column + 1);
            let finding = Finding::new("rust-macro-suppression", subject, 1, 0);
            self.result
                .suppressions
                .push(finding.at(&self.result.path, point.line));
        }
        self.tokens(node.tokens.clone());
        visit::visit_macro(self, node);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        self.within(&local.attrs, local.span(), |this| {
            visit::visit_local(this, local)
        });
    }

    fn visit_stmt_macro(&mut self, statement: &'ast syn::StmtMacro) {
        self.within(&statement.attrs, statement.span(), |this| {
            visit::visit_stmt_macro(this, statement);
        });
    }

    fn visit_expr_block(&mut self, expression: &'ast syn::ExprBlock) {
        self.within(&expression.attrs, expression.span(), |this| {
            visit::visit_expr_block(this, expression);
        });
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.block(block.brace_token.span.join(), |this| {
            visit::visit_block(this, block)
        });
    }

    fn visit_expr_match(&mut self, expression: &'ast syn::ExprMatch) {
        self.block(expression.brace_token.span.join(), |this| {
            visit::visit_expr_match(this, expression);
        });
    }
}

fn extend_expectations(expectations: &mut Vec<Expectation>, range: Location, findings: &[Finding]) {
    expectations.extend(findings.iter().filter_map(|f| {
        Some(Expectation { range, lint: f.rule.strip_prefix("rust-expect:")?.to_owned(), subject: f.subject.clone() })
    }));
}
