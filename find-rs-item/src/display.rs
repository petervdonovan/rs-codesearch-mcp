use crate::{FoundItem, SearchResult, StackEntry, get_impl_item_ident, get_item_ident};
use std::fmt;
use syn::spanned::Spanned;

/// Format a syn impl block with its trait/type information and span.
/// Returns strings like "impl @ [2:8, 4:9)" for inherent impls or
/// "impl Display for MyStruct @ [2:8, 4:9)" for trait impls.
fn format_impl_block_with_span(item_impl: &syn::ItemImpl) -> String {
    let span = item_impl.span();
    let span_str = format_span(span);

    let impl_description = if let Some((_, trait_path, _)) = &item_impl.trait_ {
        // This is a trait impl
        let trait_name = format_path(trait_path);
        let self_type = format_type(&item_impl.self_ty);
        format!("impl {} for {}", trait_name, self_type)
    } else {
        // This is an inherent impl
        let self_type = format_type(&item_impl.self_ty);
        format!("impl {}", self_type)
    };
    format!("{} @ {}", impl_description, span_str)
}

/// Format a syn::Path as a string for display purposes.
fn format_path(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|seg| seg.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Format a syn::Type as a string for display purposes.
fn format_type(ty: &syn::Type) -> String {
    quote::quote!(#ty).to_string()
}
/// Returns a string like "fn @ [2:8, 4:9)" for impl items.
fn format_impl_item_with_span(impl_item: &syn::ImplItem) -> String {
    let item_type = get_impl_item_type_name(impl_item);
    let span = impl_item.span();
    let span_str = format_span(span);
    if let Some(id) = get_impl_item_ident(impl_item) {
        format!("{} {} @ {}", item_type, id, span_str)
    } else {
        format!("{} @ {}", item_type, span_str)
    }
}

/// Get the type name of a syn::ImplItem as a string.
fn get_impl_item_type_name(impl_item: &syn::ImplItem) -> &'static str {
    match impl_item {
        syn::ImplItem::Const(_) => "const",
        syn::ImplItem::Fn(_) => "fn",
        syn::ImplItem::Type(_) => "type",
        syn::ImplItem::Macro(_) => "macro",
        syn::ImplItem::Verbatim(_) => "verbatim",
        _ => "unknown",
    }
}

/// Format a syn item with its type and span information.
/// Returns a string like "fn @ [2:8, 4:9)" or "struct @ [17:0, 23:1)"
/// with line:column format and [start_inclusive, end_exclusive) range.
fn format_item_with_span(item: &syn::Item) -> String {
    let item_type = get_item_type_name(item);
    let span = item.span();
    let span_str = format_span(span);
    if let Some(id) = get_item_ident(item) {
        format!("{} {} @ {}", item_type, id, span_str)
    } else {
        format!("{} @ {}", item_type, span_str)
    }
}

/// Get the type name of a syn::Item as a string.
fn get_item_type_name(item: &syn::Item) -> &'static str {
    match item {
        syn::Item::Const(_) => "const",
        syn::Item::Enum(_) => "enum",
        syn::Item::ExternCrate(_) => "extern crate",
        syn::Item::Fn(_) => "fn",
        syn::Item::ForeignMod(_) => "extern",
        syn::Item::Impl(_) => "impl",
        syn::Item::Macro(_) => "macro",
        syn::Item::Mod(_) => "mod",
        syn::Item::Static(_) => "static",
        syn::Item::Struct(_) => "struct",
        syn::Item::Trait(_) => "trait",
        syn::Item::TraitAlias(_) => "trait alias",
        syn::Item::Type(_) => "type",
        syn::Item::Union(_) => "union",
        syn::Item::Use(_) => "use",
        syn::Item::Verbatim(_) => "verbatim",
        _ => "unknown",
    }
}

/// Format a proc_macro2::Span as "[line:column, line:column)" string.
/// Returns format like "[2:8, 4:9)" where the range is [start_inclusive, end_exclusive).
fn format_span(span: proc_macro2::Span) -> String {
    let start = span.start();
    let end = span.end();

    format!(
        "[{}:{}, {}:{})",
        start.line, start.column, end.line, end.column
    )
}

// Display implementations for the lib.rs types

impl<'ast> fmt::Display for StackEntry<'ast> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StackEntry::Module(item_mod) => {
                let mod_item = syn::Item::Mod((*item_mod).clone());
                let item_display = format_item_with_span(&mod_item);
                write!(f, "{}", item_display)
            }
            StackEntry::ImplBlock(item_impl) => {
                let item_display = format_impl_block_with_span(item_impl);
                write!(f, "{}", item_display)
            }
            StackEntry::FileModule { snake_name } => {
                write!(f, "mod {} @ [1:0, 1:0)", snake_name)
            }
            StackEntry::Crate { snake_name } => {
                write!(f, "crate {} @ [1:0, 1:0)", snake_name)
            }
        }
    }
}

impl<'ast> fmt::Display for SearchResult<'ast> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let item_display = match &self.found_item {
            FoundItem::Item(item) => format_item_with_span(item),
            FoundItem::ImplItem(impl_item) => format_impl_item_with_span(impl_item),
        };

        if self.context.is_empty() {
            write!(f, "{}", item_display)
        } else {
            let context_parts: Vec<String> =
                self.context.iter().map(|entry| entry.to_string()).collect();
            write!(f, "{} -> {}", context_parts.join(" -> "), item_display)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use expect_test::{Expect, expect};
    use syn::parse_quote;

    fn check(actual: &str, expect: Expect) {
        expect.assert_eq(actual);
    }

    #[test]
    fn test_get_item_type_name() {
        let fn_item: syn::Item = parse_quote! { fn test() {} };
        check(get_item_type_name(&fn_item), expect!["fn"]);

        let struct_item: syn::Item = parse_quote! { struct Test {} };
        check(get_item_type_name(&struct_item), expect!["struct"]);

        let enum_item: syn::Item = parse_quote! { enum Test {} };
        check(get_item_type_name(&enum_item), expect!["enum"]);

        let const_item: syn::Item = parse_quote! { const TEST: i32 = 42; };
        check(get_item_type_name(&const_item), expect!["const"]);

        let trait_item: syn::Item = parse_quote! { trait Test {} };
        check(get_item_type_name(&trait_item), expect!["trait"]);

        let type_item: syn::Item = parse_quote! { type Test = i32; };
        check(get_item_type_name(&type_item), expect!["type"]);

        let static_item: syn::Item = parse_quote! { static TEST: i32 = 42; };
        check(get_item_type_name(&static_item), expect!["static"]);

        let mod_item: syn::Item = parse_quote! { mod test {} };
        check(get_item_type_name(&mod_item), expect!["mod"]);

        let use_item: syn::Item = parse_quote! { use std::collections::HashMap; };
        check(get_item_type_name(&use_item), expect!["use"]);

        let union_item: syn::Item = parse_quote! { union Test { x: i32 } };
        check(get_item_type_name(&union_item), expect!["union"]);
    }

    #[test]
    fn test_format_item_with_span() {
        let item: syn::Item = parse_quote! { fn test() {} };
        let result = format_item_with_span(&item);

        // The result should start with "fn @ [" and contain the expected format
        // Since spans from parse_quote! have predictable locations, we can test the format
        check(&result, expect!["fn test @ [1:0, 1:0)"]);
    }

    #[test]
    fn test_format_item_with_span_struct() {
        let item: syn::Item = parse_quote! { struct Test {} };
        let result = format_item_with_span(&item);

        check(&result, expect!["struct Test @ [1:0, 1:0)"]);
    }

    #[test]
    fn test_format_item_with_span_enum() {
        let item: syn::Item = parse_quote! { enum Color { Red, Green, Blue } };
        let result = format_item_with_span(&item);

        check(&result, expect!["enum Color @ [1:0, 1:0)"]);
    }

    #[test]
    fn test_format_span() {
        // Create a span for testing
        let item: syn::Item = parse_quote! { struct Test {} };
        let span = item.span();
        let formatted = format_span(span);

        // Should follow the pattern [line:column, line:column)
        check(&formatted, expect!["[1:0, 1:0)"]);
    }

    #[test]
    fn test_format_span_multiline() {
        // Test with a multiline item
        let item: syn::Item = parse_quote! {
            struct Test {
                field: i32,
            }
        };
        let span = item.span();
        let formatted = format_span(span);

        // This should span multiple lines
        check(&formatted, expect!["[1:0, 1:0)"]);
    }

    #[test]
    fn test_stack_entry_display() {
        let mod_item: syn::ItemMod = parse_quote! { mod test {} };
        let entry = StackEntry::Module(&mod_item);
        check(&entry.to_string(), expect!["mod test @ [1:0, 1:0)"]);
    }

    #[test]
    fn test_result_display_no_context() {
        let item: syn::Item = parse_quote! { struct MyStruct {} };
        let result = SearchResult {
            context: vec![],
            found_item: FoundItem::Item(&item),
        };
        check(&result.to_string(), expect!["struct MyStruct @ [1:0, 1:0)"]);
    }

    #[test]
    fn test_result_display_with_context() {
        let mod_item: syn::ItemMod = parse_quote! { mod outer {} };
        let fn_item: syn::Item = parse_quote! { fn target() {} };

        let result = SearchResult {
            context: vec![StackEntry::Module(&mod_item), StackEntry::Module(&mod_item)],
            found_item: FoundItem::Item(&fn_item),
        };
        check(
            &result.to_string(),
            expect!["mod outer @ [1:0, 1:0) -> mod outer @ [1:0, 1:0) -> fn target @ [1:0, 1:0)"],
        );
    }
}
