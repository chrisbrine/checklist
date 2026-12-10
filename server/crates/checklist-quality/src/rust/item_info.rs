use syn::{Attribute, Ident, Item, UseTree, Visibility};

use super::symbols;

pub(super) struct ItemInfo<'a> {
    pub(super) name: String,
    pub(super) attrs: &'a [Attribute],
    pub(super) public: bool,
    pub(super) candidate: bool,
}

impl<'a> ItemInfo<'a> {
    pub(super) fn named(
        ident: &Ident,
        attrs: &'a [Attribute],
        visibility: Option<&Visibility>,
    ) -> Self {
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

pub(super) fn item_info(item: &Item) -> Option<ItemInfo<'_>> {
    let info = match item {
        Item::Const(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Enum(node) => ItemInfo::named(&node.ident, &node.attrs, Some(&node.vis)),
        Item::Fn(node) => {
            let mut info = ItemInfo::named(&node.sig.ident, &node.attrs, Some(&node.vis));
            info.candidate = !symbols::wasm_export(&node.attrs);
            info
        }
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

pub(super) fn exported_names(tree: &UseTree, parent: Option<&Ident>) -> Vec<String> {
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

pub(super) fn ident_name(ident: &Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").unwrap_or(&name).into()
}
