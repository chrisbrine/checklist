use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, ForeignItem, Ident, ImplItem, Item, Member, TraitItem, UseTree, Visibility};

use super::{Declaration, Location, ModuleLink, Reference, RustFile, modules, symbols};

pub(super) struct Analyzer {
    pub(super) result: RustFile,
    scope: String,
    directory: Vec<String>,
    test_only: bool,
    trait_impl: bool,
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
            depth: 0,
        }
    }

    fn within(&mut self, attrs: &[Attribute], span: Span, visit: impl FnOnce(&mut Self)) {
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

    fn named(&mut self, name: &str, span: Span, visit: impl FnOnce(&mut Self)) {
        let subject = format!("{}::{name}", self.scope);
        let old_subject = std::mem::replace(&mut self.scope, subject.clone());
        self.result.scopes.push((Location::of(span), subject));
        visit(self);
        self.scope = old_subject;
    }

    fn declare_when(&mut self, should_declare: bool, name: &str, span: Span, public: bool) {
        if should_declare {
            self.declare(name, span, public);
        }
    }

    fn declare(&mut self, name: &str, span: Span, public: bool) {
        self.result.declarations.push(Declaration {
            name: name.into(),
            subject: self.scope.clone(),
            range: Location::of(span),
            public,
            test_only: self.test_only,
        });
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

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Ident(ident) => self.reference(&ident),
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                    self.block(group.span(), |this| this.tokens(group.stream()));
                }
                TokenTree::Group(group) => self.tokens(group.stream()),
                _ => {}
            }
        }
    }

    fn block(&mut self, span: Span, visit: impl FnOnce(&mut Self)) {
        self.depth += 1;
        self.result.blocks.push((Location::of(span), self.depth));
        visit(self);
        self.depth -= 1;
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
        self.within(info.attrs, span, |this| {
            this.named(&info.name, span, |this| {
                this.declare_when(info.candidate, &info.name, span, info.public);
                visit::visit_item(this, item);
            });
        });
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let name = ident_name(&module.ident);
        if let Some((braces, _)) = &module.content {
            self.directory.push(name);
            self.block(braces.span.join(), |this| {
                visit::visit_item_mod(this, module)
            });
            self.directory.pop();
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
            let span = item.span();
            for name in exported_names(&item.tree, None) {
                let subject = format!("{}::{name}", self.scope);
                self.result.declarations.push(Declaration {
                    name,
                    subject,
                    range: Location::of(span),
                    public: true,
                    test_only: self.test_only,
                });
            }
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
        self.within(info.attrs, span, |this| {
            this.named(&info.name, span, |this| {
                this.declare_when(!this.trait_impl, &info.name, span, info.public);
                visit::visit_impl_item(this, item);
            });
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
        self.within(attrs, span, |this| {
            this.named(&ident_name(name), span, |this| {
                visit::visit_trait_item(this, item)
            });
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
        self.within(info.attrs, span, |this| {
            this.named(&info.name, span, |this| {
                this.declare(&info.name, span, info.public);
                visit::visit_foreign_item(this, item);
            });
        });
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        let Some(name) = field.ident.as_ref().map(ident_name) else {
            return visit::visit_field(self, field);
        };
        let span = field.span();
        let public = matches!(field.vis, Visibility::Public(_));
        self.within(&field.attrs, span, |this| {
            this.named(&name, span, |this| {
                this.declare_when(public, &name, span, public);
                visit::visit_field(this, field);
            });
        });
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.within(&variant.attrs, variant.span(), |this| {
            this.named(&ident_name(&variant.ident), variant.span(), |this| {
                visit::visit_variant(this, variant);
            });
        });
    }

    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        symbols::suppression(
            &self.result.path,
            &self.scope,
            &attribute.meta,
            &mut self.result.suppressions,
        );
        if attribute.path().is_ident("derive")
            && let syn::Meta::List(list) = &attribute.meta
        {
            self.tokens(list.tokens.clone());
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
            let path = modules::include_path(node);
            let name = path.as_deref().map_or_else(String::new, modules::file_stem);
            if path.is_none() {
                modules::unresolved(&mut self.result, &self.scope, node);
            }
            self.module_link(name, path, true);
        }
        self.tokens(node.tokens.clone());
        visit::visit_macro(self, node);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if local.attrs.is_empty() {
            return visit::visit_local(self, local);
        }
        self.within(&local.attrs, local.span(), |this| {
            visit::visit_local(this, local)
        });
    }

    fn visit_stmt_macro(&mut self, statement: &'ast syn::StmtMacro) {
        if statement.attrs.is_empty() {
            return visit::visit_stmt_macro(self, statement);
        }
        self.within(&statement.attrs, statement.span(), |this| {
            visit::visit_stmt_macro(this, statement);
        });
    }

    fn visit_expr_block(&mut self, expression: &'ast syn::ExprBlock) {
        if expression.attrs.is_empty() {
            return visit::visit_expr_block(self, expression);
        }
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

struct ItemInfo<'a> {
    name: String,
    attrs: &'a [Attribute],
    public: bool,
    candidate: bool,
}

impl<'a> ItemInfo<'a> {
    fn named(ident: &Ident, attrs: &'a [Attribute], visibility: Option<&Visibility>) -> Self {
        let public = matches!(visibility, Some(Visibility::Public(_)));
        Self {
            name: ident_name(ident),
            attrs,
            public,
            candidate: true,
        }
    }

    fn scope(name: String, attrs: &'a [Attribute]) -> Self {
        Self {
            name,
            attrs,
            public: false,
            candidate: false,
        }
    }
}

fn item_info(item: &Item) -> Option<ItemInfo<'_>> {
    let info = match item {
        Item::Const(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Enum(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Fn(node) => ItemInfo::named(&node.sig.ident, &node.attrs, Some(&node.vis)),
        Item::Mod(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Static(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Struct(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Trait(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::TraitAlias(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Type(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Union(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Impl(node) => ItemInfo::scope(impl_qualifier(node), &node.attrs),
        Item::Macro(node) => macro_info(node),
        Item::Use(node) => {
            ItemInfo::scope(format!("use {}", use_qualifier(&node.tree)), &node.attrs)
        }
        Item::ExternCrate(node) => ItemInfo::scope(ident_name(&node.ident), &node.attrs),
        Item::ForeignMod(node) => ItemInfo::scope("extern".into(), &node.attrs),
        _ => return None,
    };
    Some(info)
}

fn macro_info(node: &syn::ItemMacro) -> ItemInfo<'_> {
    if let Some(ident) = &node.ident {
        let mut info = ItemInfo::named(ident, &node.attrs, None);
        info.public = node
            .attrs
            .iter()
            .any(|attribute| attribute.path().is_ident("macro_export"));
        info
    } else {
        ItemInfo::scope(format!("{}!", path_name(&node.mac.path)), &node.attrs)
    }
}

fn use_qualifier(tree: &UseTree) -> String {
    match tree {
        UseTree::Path(path) => {
            format!("{}::{}", ident_name(&path.ident), use_qualifier(&path.tree))
        }
        UseTree::Name(name) => ident_name(&name.ident),
        UseTree::Rename(rename) => ident_name(&rename.rename),
        UseTree::Glob(_) => "*".into(),
        UseTree::Group(group) => {
            let names: Vec<_> = group.items.iter().map(use_qualifier).collect();
            format!("{{{}}}", names.join(", "))
        }
    }
}

fn exported_names(tree: &UseTree, parent: Option<&Ident>) -> Vec<String> {
    match tree {
        UseTree::Path(path) => exported_names(&path.tree, Some(&path.ident)),
        UseTree::Name(name) if name.ident == "self" => parent.into_iter().map(ident_name).collect(),
        UseTree::Name(name) => vec![ident_name(&name.ident)],
        UseTree::Rename(rename) if rename.rename != "_" => vec![ident_name(&rename.rename)],
        UseTree::Group(group) => group
            .items
            .iter()
            .flat_map(|item| exported_names(item, parent))
            .collect(),
        _ => Vec::new(),
    }
}

fn impl_qualifier(node: &syn::ItemImpl) -> String {
    let name = match node.self_ty.as_ref() {
        syn::Type::Path(path) => path_name(&path.path),
        _ => "<type>".into(),
    };
    if let Some((_, trait_path, _)) = &node.trait_ {
        format!("<{name} as {}>", path_name(trait_path))
    } else {
        name
    }
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|segment| ident_name(&segment.ident))
        .collect::<Vec<_>>()
        .join("::")
}

fn ident_name(ident: &Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").unwrap_or(&name).into()
}
