use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{FoundItem, SearchResult, StackEntry};

/// Line/column with proc-macro2 conventions: 1-based lines, 0-based byte columns.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct LineColumn {
    pub line: u32,
    pub column: u32,
}

/// Span with start/end LineColumn.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct Span {
    pub start: LineColumn,
    pub end: LineColumn,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Module,
    Function,
    Struct,
    Enum,
    Union,
    Trait,
    TypeAlias,
    Const,
    Static,
    TraitAlias,
    Use,
    ExternCrate,
    MacroRules,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImplItemKind {
    Function,
    Const,
    Type,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Crate,
    FileModule,
    Module,
    Impl,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextEntry {
    pub kind: ContextKind,
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemContainerKind {
    Item,
    ImplItem,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ItemRef {
    pub container: ItemContainerKind,
    pub kind: String, // ItemKind or ImplItemKind as string enums
    pub name: String,
    pub span: Span,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ErrorInfo {
    pub kind: String, // parse_error, io_error, timeout, partial_parse
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SearchResultJson {
    pub file: String,
    pub context: Vec<ContextEntry>,
    pub item: ItemRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ErrorInfo>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SearchResultsResponse {
    pub query: String,
    pub results: Vec<SearchResultJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ErrorInfo>>,
}

fn lc_from(proc: proc_macro2::LineColumn) -> LineColumn {
    LineColumn {
        line: proc.line as u32,
        column: proc.column as u32,
    }
}

fn span_from_spanned<T: syn::spanned::Spanned>(node: &T) -> Span {
    let sp = node.span();
    // When span-locations are not available, proc-macro2 returns 0/0; we keep as-is per plan.
    let start = lc_from(sp.start());
    let end = lc_from(sp.end());
    Span { start, end }
}

fn context_entry_from(entry: &StackEntry) -> ContextEntry {
    match entry {
        StackEntry::Crate { snake_name } => ContextEntry {
            kind: ContextKind::Crate,
            name: format!("crate {}", snake_name),
            span: span_from_spanned(snake_name),
        },
        StackEntry::FileModule { snake_name } => ContextEntry {
            kind: ContextKind::FileModule,
            name: format!("mod {}", snake_name),
            span: span_from_spanned(snake_name),
        },
        StackEntry::Module(item_mod) => ContextEntry {
            kind: ContextKind::Module,
            name: format!("mod {}", item_mod.ident),
            span: span_from_spanned(item_mod),
        },
        StackEntry::ImplBlock(item_impl) => {
            let name = if let Some((_, tr, _)) = &item_impl.trait_ {
                let tr_s = quote::quote!(#tr).to_string();
                let self_s = quote::quote!(#item_impl.self_ty).to_string();
                format!("impl {} for {}", tr_s, self_s)
            } else {
                let self_s = quote::quote!(#item_impl.self_ty).to_string();
                format!("impl {}", self_s)
            };
            ContextEntry {
                kind: ContextKind::Impl,
                name,
                span: span_from_spanned(item_impl),
            }
        }
    }
}

fn item_kind_str(item: &syn::Item) -> String {
    match item {
        syn::Item::Mod(_) => "module",
        syn::Item::Fn(_) => "function",
        syn::Item::Struct(_) => "struct",
        syn::Item::Enum(_) => "enum",
        syn::Item::Union(_) => "union",
        syn::Item::Trait(_) => "trait",
        syn::Item::Type(_) => "type_alias",
        syn::Item::Const(_) => "const",
        syn::Item::Static(_) => "static",
        syn::Item::TraitAlias(_) => "trait_alias",
        syn::Item::Use(_) => "use",
        syn::Item::ExternCrate(_) => "extern_crate",
        syn::Item::Macro(_) => "macro_rules",
        _ => "unknown",
    }
    .to_string()
}

fn impl_item_kind_str(item: &syn::ImplItem) -> String {
    match item {
        syn::ImplItem::Fn(_) => "function",
        syn::ImplItem::Const(_) => "const",
        syn::ImplItem::Type(_) => "type",
        _ => "function",
    }
    .to_string()
}

#[allow(clippy::collapsible_if)]
fn docs_from_attrs(attrs: &[syn::Attribute]) -> Option<String> {
    let mut acc = String::new();
    for attr in attrs {
        if attr.path().is_ident("doc") {
            if let syn::Meta::NameValue(nv) = &attr.meta {
                if let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(l), .. }) = &nv.value {
                    if !acc.is_empty() { acc.push('\n'); }
                    acc.push_str(&l.value());
                }
            }
        }
    }
    if acc.is_empty() { None } else { Some(acc) }
}

fn item_name(item: &syn::Item) -> String {
    crate::get_item_ident(item)
        .map(|i| i.to_string())
        .unwrap_or_else(|| "<unnamed>".to_string())
}

fn impl_item_name(item: &syn::ImplItem) -> String {
    crate::get_impl_item_ident(item)
        .map(|i| i.to_string())
        .unwrap_or_else(|| "<unnamed>".to_string())
}

fn item_docs(item: &syn::Item) -> Option<String> {
    match item {
        syn::Item::Fn(i) => docs_from_attrs(&i.attrs),
        syn::Item::Struct(i) => docs_from_attrs(&i.attrs),
        syn::Item::Enum(i) => docs_from_attrs(&i.attrs),
        syn::Item::Trait(i) => docs_from_attrs(&i.attrs),
        syn::Item::Type(i) => docs_from_attrs(&i.attrs),
        syn::Item::Const(i) => docs_from_attrs(&i.attrs),
        syn::Item::Static(i) => docs_from_attrs(&i.attrs),
        syn::Item::Mod(i) => docs_from_attrs(&i.attrs),
        syn::Item::Union(i) => docs_from_attrs(&i.attrs),
        syn::Item::TraitAlias(i) => docs_from_attrs(&i.attrs),
        _ => None,
    }
}

fn impl_item_docs(item: &syn::ImplItem) -> Option<String> {
    match item {
        syn::ImplItem::Fn(i) => docs_from_attrs(&i.attrs),
        syn::ImplItem::Const(i) => docs_from_attrs(&i.attrs),
        syn::ImplItem::Type(i) => docs_from_attrs(&i.attrs),
        _ => None,
    }
}

pub fn to_item_ref(found: &FoundItem) -> ItemRef {
    match found {
        FoundItem::Item(it) => ItemRef {
            container: ItemContainerKind::Item,
            kind: item_kind_str(it),
            name: item_name(it),
            span: span_from_spanned(it),
            docs: item_docs(it),
        },
        FoundItem::ImplItem(it) => ItemRef {
            container: ItemContainerKind::ImplItem,
            kind: impl_item_kind_str(it),
            name: impl_item_name(it),
            span: span_from_spanned(it),
            docs: impl_item_docs(it),
        },
    }
}

pub fn to_context_linear(context: &[StackEntry]) -> Vec<ContextEntry> {
    context.iter().map(context_entry_from).collect()
}

impl<'a> SearchResult<'a> {
    /// Convert a SearchResult plus file path into serializable JSON shape.
    pub fn to_json(&self, file: &std::path::Path) -> SearchResultJson {
        SearchResultJson {
            file: file.display().to_string(),
            context: to_context_linear(&self.context),
            item: to_item_ref(&self.found_item),
            errors: None,
        }
    }
}

#[cfg(test)]
mod tests {
        use super::*;

        fn to_pretty_json(v: &impl serde::Serialize) -> String {
                serde_json::to_string_pretty(v).unwrap() + "\n"
        }

        #[test]
        fn json_item_function_no_context() {
                let file: syn::File = syn::parse_quote! {
                        /// doc line 1
                        /// doc line 2
                        fn hello() {}
                };
                let query = crate::Query::new("hello").unwrap();
                let results = crate::find(&file, &query);
                assert_eq!(results.len(), 1);
            let j = results[0].to_json(std::path::Path::new("src/lib.rs"));
            assert_eq!(j.file, "src/lib.rs");
            assert!(j.errors.is_none());
            assert!(j.context.is_empty());
            assert_eq!(j.item.container, ItemContainerKind::Item);
            assert_eq!(j.item.kind, "function");
            assert_eq!(j.item.name, "hello");
            assert_eq!(j.item.docs.as_deref(), Some(" doc line 1\n doc line 2"));
            assert_eq!(j.item.span.start.line, 1);
            assert_eq!(j.item.span.start.column, 0);
        }

        #[test]
        fn json_context_impl_naming() {
                let impl_block: syn::ItemImpl = syn::parse_quote! {
                        impl std::fmt::Display for MyStruct {
                                fn fmt(&self) -> String { String::new() }
                        }
                };
                let impl_item_fn: syn::ImplItem = syn::parse_quote! { fn fmt(&self) -> String { String::new() } };

                let sr = crate::SearchResult {
                        context: vec![StackEntry::ImplBlock(&impl_block)],
                        found_item: crate::FoundItem::ImplItem(&impl_item_fn),
                };
                let j = sr.to_json(std::path::Path::new("src/lib.rs"));
            let got = to_pretty_json(&j);
            // Name starts with impl, includes trait and type names (format from quote! not strictly fixed)
            assert!(got.contains("\"name\": \"impl "));
            assert!(got.contains("Display"));
            assert!(got.contains("MyStruct"));
            assert!(got.contains("\"container\": \"impl_item\""));
        }
}
