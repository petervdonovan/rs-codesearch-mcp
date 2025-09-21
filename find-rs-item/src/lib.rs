use syn::visit::Visit;

mod arenas;
mod display;
pub mod fs;
pub mod fs_provider;
pub mod fs_providers;
pub mod full_sha;
pub mod workspace_cached;
pub use arenas::FindRsItemArenas;
pub mod json_types;

/// Find all items with paths matching the given query.
pub fn find<'ast>(f: &'ast syn::File, query: &Query) -> Vec<SearchResult<'ast>> {
    find_with_context(f, query, Vec::new())
}

/// Find all items with paths matching the given query, starting with the given context stack.
/// This allows filesystem search to inject crate and module context before the search begins,
/// enabling queries like "crate_name::MyStruct" to work correctly.
pub fn find_with_context<'ast>(
    f: &'ast syn::File,
    query: &Query,
    initial_context: Vec<StackEntry<'ast>>,
) -> Vec<SearchResult<'ast>> {
    let mut visitor = SearchVisitor {
        stack: initial_context,
        query,
        results: Vec::new(),
        scopes: vec![Scope {
            use_statements: Vec::new(),
        }],
    };

    visitor.visit_file(f);
    visitor.results
}

pub struct Query {
    /// Must be a TypePath; angle-bracketed or parenthesized generic arguments are ignored.
    path_suffix: syn::TypePath,
}

impl Query {
    /// Create a new Query from a TypePath string.
    pub fn new(path_str: &str) -> Result<Self, syn::Error> {
        let type_path: syn::TypePath = syn::parse_str(path_str)?;
        Ok(Query {
            path_suffix: type_path,
        })
    }
}

pub struct SearchResult<'ast> {
    context: Vec<StackEntry<'ast>>,
    found_item: FoundItem<'ast>,
}

#[derive(Clone)]
pub enum FoundItem<'ast> {
    Item(&'ast syn::Item),
    ImplItem(&'ast syn::ImplItem),
}

struct SearchVisitor<'a, 'ast> {
    stack: Vec<StackEntry<'ast>>,
    query: &'a Query,
    results: Vec<SearchResult<'ast>>,
    scopes: Vec<Scope<'ast>>,
}

struct Scope<'ast> {
    use_statements: Vec<&'ast syn::ItemUse>,
}

#[derive(Clone)]
pub enum StackEntry<'ast> {
    Module(&'ast syn::ItemMod),
    ImplBlock(&'ast syn::ItemImpl),
    FileModule { snake_name: &'ast syn::Ident },
    Crate { snake_name: &'ast syn::Ident },
}

impl<'a, 'ast> Visit<'ast> for SearchVisitor<'a, 'ast> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        // Track use statements in the current scope
        if let syn::Item::Use(use_item) = item
            && let Some(current_scope) = self.scopes.last_mut()
        {
            current_scope.use_statements.push(use_item);
        }

        // Check if this item matches our query
        if self.item_matches(item) {
            let result = SearchResult {
                context: self.stack.clone(),
                found_item: FoundItem::Item(item),
            };
            self.results.push(result);
        }

        syn::visit::visit_item(self, item);
    }

    fn visit_item_mod(&mut self, item_mod: &'ast syn::ItemMod) {
        // Push this module to the stack
        let stack_entry = StackEntry::Module(item_mod);
        self.stack.push(stack_entry);

        self.scopes.push(Scope {
            use_statements: Vec::new(),
        });

        syn::visit::visit_item_mod(self, item_mod);

        self.stack.pop();
        self.scopes.pop();
    }

    fn visit_item_impl(&mut self, item_impl: &'ast syn::ItemImpl) {
        // Check if this impl block could potentially match our query before recursing
        if !self.impl_block_could_match(item_impl) {
            return; // Don't recurse into impl blocks that can't match
        }

        // Push this impl block to the stack since it could match
        let stack_entry = StackEntry::ImplBlock(item_impl);
        self.stack.push(stack_entry);

        syn::visit::visit_item_impl(self, item_impl);

        // Pop the impl block from the stack
        self.stack.pop();
    }

    fn visit_impl_item(&mut self, impl_item: &'ast syn::ImplItem) {
        // Check if this impl item matches our query
        if self.impl_item_matches(impl_item) {
            let result = SearchResult {
                context: self.stack.clone(),
                found_item: FoundItem::ImplItem(impl_item),
            };
            self.results.push(result);
        }

        syn::visit::visit_impl_item(self, impl_item);
    }
}

impl<'a, 'ast> SearchVisitor<'a, 'ast> {
    /// Try to fully qualify a path using the tracked use statements
    fn try_qualify_path(&self, path: &syn::Path) -> Vec<syn::Path> {
        let mut candidates = vec![path.clone()]; // Original path as fallback

        // Try to expand the path using use statements that are currently in scope
        for scope in &self.scopes {
            for use_item in &scope.use_statements {
                if let Some(qualified_path) = self.expand_path_with_use(path, use_item) {
                    candidates.push(qualified_path);
                }
            }
        }

        candidates
    }

    /// Try to expand a path using a specific use statement
    fn expand_path_with_use(&self, path: &syn::Path, use_item: &syn::ItemUse) -> Option<syn::Path> {
        Self::expand_path_with_use_tree(
            path,
            &use_item.tree,
            &syn::Path {
                leading_colon: use_item.leading_colon,
                segments: syn::punctuated::Punctuated::new(),
            },
        )
    }

    /// Recursively expand a path using a use tree
    fn expand_path_with_use_tree(
        path: &syn::Path,
        use_tree: &syn::UseTree,
        prefix: &syn::Path,
    ) -> Option<syn::Path> {
        match use_tree {
            syn::UseTree::Path(use_path) => {
                let mut new_prefix = prefix.clone();
                new_prefix.segments.push(use_path.ident.clone().into());
                Self::expand_path_with_use_tree(path, &use_path.tree, &new_prefix)
            }
            syn::UseTree::Name(use_name) => {
                // Check if this use statement applies to our path
                if let Some(first_segment) = path.segments.first()
                    && first_segment.ident == use_name.ident
                {
                    // Replace the first segment with the full prefix
                    let mut qualified_path = prefix.clone();
                    qualified_path.segments.push(use_name.ident.clone().into());

                    // Add the remaining segments from the original path
                    for segment in path.segments.iter().skip(1) {
                        qualified_path.segments.push(segment.clone());
                    }

                    return Some(qualified_path);
                }
                None
            }
            syn::UseTree::Rename(use_rename) => {
                // Check if this rename applies to our path
                if let Some(first_segment) = path.segments.first()
                    && first_segment.ident == use_rename.rename
                {
                    // Replace the renamed identifier with the original
                    let mut qualified_path = prefix.clone();
                    qualified_path
                        .segments
                        .push(use_rename.ident.clone().into());

                    // Add the remaining segments from the original path
                    for segment in path.segments.iter().skip(1) {
                        qualified_path.segments.push(segment.clone());
                    }

                    return Some(qualified_path);
                }
                None
            }
            syn::UseTree::Glob(_) => {
                // For glob imports, we can't easily determine what was imported
                // without more sophisticated analysis, so skip for now
                None
            }
            syn::UseTree::Group(use_group) => {
                // Try each item in the group
                for tree in &use_group.items {
                    if let Some(qualified) = Self::expand_path_with_use_tree(path, tree, prefix) {
                        return Some(qualified);
                    }
                }
                None
            }
        }
    }

    fn get_stack_entry_ident(stack_entry: &StackEntry<'ast>) -> &'ast syn::Ident {
        match stack_entry {
            StackEntry::Module(item_mod) => &item_mod.ident,
            StackEntry::ImplBlock(item_impl) => {
                // For impl blocks, extract the type identifier
                match &*item_impl.self_ty {
                    syn::Type::Path(type_path) => &type_path.path.segments.last().unwrap().ident,
                    _ => panic!("Unsupported impl type"),
                }
            }
            StackEntry::FileModule { snake_name } => snake_name,
            StackEntry::Crate { snake_name } => snake_name,
        }
    }

    fn item_matches(&self, item: &syn::Item) -> bool {
        // Get the identifier from the item
        let item_ident = get_item_ident(item);

        item_ident.is_some_and(|ident| self.path_matches(ident))
    }

    fn impl_block_could_match(&self, item_impl: &syn::ItemImpl) -> bool {
        // Check if we have a qualified path like <Type as Trait>::item
        // For simple paths (no qualification), any impl block could potentially match
        // since we might be looking for items like "new" or "method" that could be in any impl
        match &self.query.path_suffix.qself {
            Some(qself) => self.impl_block_matches_qualified_path(item_impl, qself),
            None => true,
        }
    }

    fn impl_item_matches(&self, impl_item: &syn::ImplItem) -> bool {
        // Get the identifier from the impl item
        let item_ident = match impl_item {
            syn::ImplItem::Fn(impl_item_fn) => Some(&impl_item_fn.sig.ident),
            syn::ImplItem::Const(impl_item_const) => Some(&impl_item_const.ident),
            syn::ImplItem::Type(impl_item_type) => Some(&impl_item_type.ident),
            // Items without simple identifiers
            syn::ImplItem::Macro(_) | syn::ImplItem::Verbatim(_) | _ => None,
        };

        // Since we only recurse into impl blocks that could match, we just need to check
        // if the item identifier matches the final segment of the query path
        item_ident
            .zip(self.query.path_suffix.path.segments.last())
            .is_some_and(|(item_ident, last_segment)| item_ident == &last_segment.ident)
    }

    fn impl_block_matches_qualified_path(
        &self,
        impl_block: &syn::ItemImpl,
        qself: &syn::QSelf,
    ) -> bool {
        // Extract the self type from the qualified path (e.g., "Type" from "<Type as Trait>")
        let qself_type = &qself.ty;

        // Check if the impl block's self type matches and it's a trait impl
        self.types_match(&impl_block.self_ty, qself_type)
            && impl_block
                .trait_
                .as_ref()
                .is_some_and(|(_, trait_path, _)| {
                    let trait_segments: Vec<_> = self
                        .query
                        .path_suffix
                        .path
                        .segments
                        .iter()
                        .take(self.query.path_suffix.path.segments.len() - 1) // All segments except the last one (which is the item name)
                        .collect();
                    self.trait_paths_match(trait_path, &trait_segments)
                })
    }

    fn types_match(&self, impl_type: &syn::Type, query_type: &syn::Type) -> bool {
        // For TypePath variants, try qualification-aware matching
        match (impl_type, query_type) {
            (syn::Type::Path(impl_path), syn::Type::Path(query_path)) => {
                self.type_paths_match_with_qualification(impl_path, query_path)
            }
            // For other type variants, fall back to string comparison as a last resort
            _ => {
                let impl_type_str = quote::quote!(#impl_type).to_string();
                let query_type_str = quote::quote!(#query_type).to_string();
                impl_type_str == query_type_str
            }
        }
    }

    fn type_paths_match_with_qualification(
        &self,
        impl_path: &syn::TypePath,
        query_path: &syn::TypePath,
    ) -> bool {
        // First try direct structural comparison
        if self.type_paths_match(impl_path, query_path) {
            return true;
        }

        // If direct comparison fails, try qualification-aware matching
        // For now, focus on the path part (ignoring qself for simplicity)
        if impl_path.qself.is_none() && query_path.qself.is_none() {
            self.paths_match_with_qualification(&impl_path.path, &query_path.path)
        } else {
            false
        }
    }

    fn paths_match_with_qualification(
        &self,
        impl_path: &syn::Path,
        query_path: &syn::Path,
    ) -> bool {
        eprintln!(
            "Checking qualification match between {} and {}",
            quote::quote!(#impl_path),
            quote::quote!(#query_path)
        );

        // Try qualifying the impl_path and see if it matches query_path
        let impl_candidates = self.try_qualify_path(impl_path);
        eprintln!(
            "  impl_candidates: {:?}",
            impl_candidates
                .iter()
                .map(|p| quote::quote!(#p).to_string())
                .collect::<Vec<_>>()
        );
        for impl_candidate in &impl_candidates {
            if self.paths_equal_suffix(impl_candidate, query_path) {
                eprintln!(
                    "  Found match: {} ~ {}",
                    quote::quote!(#impl_candidate),
                    quote::quote!(#query_path)
                );
                return true;
            }
        }

        // Try qualifying the query_path and see if it matches impl_path
        let query_candidates = self.try_qualify_path(query_path);
        eprintln!(
            "  query_candidates: {:?}",
            query_candidates
                .iter()
                .map(|p| quote::quote!(#p).to_string())
                .collect::<Vec<_>>()
        );
        for query_candidate in &query_candidates {
            if self.paths_equal_suffix(impl_path, query_candidate) {
                eprintln!(
                    "  Found match: {} ~ {}",
                    quote::quote!(#impl_path),
                    quote::quote!(#query_candidate)
                );
                return true;
            }
        }

        // Try suffix matching between all candidates
        for impl_candidate in &impl_candidates {
            for query_candidate in &query_candidates {
                if self.paths_equal_suffix(impl_candidate, query_candidate) {
                    eprintln!(
                        "  Found match between candidates: {} ~ {}",
                        quote::quote!(#impl_candidate),
                        quote::quote!(#query_candidate)
                    );
                    return true;
                }
            }
        }

        eprintln!("  No match found");
        false
    }

    fn paths_equal_suffix(&self, path1: &syn::Path, path2: &syn::Path) -> bool {
        // Check if one path is a suffix of the other (allowing different qualification levels)
        let seg1: Vec<_> = path1.segments.iter().map(|s| &s.ident).collect();
        let seg2: Vec<_> = path2.segments.iter().map(|s| &s.ident).collect();

        // If lengths are equal, do exact comparison
        if seg1.len() == seg2.len() {
            return seg1 == seg2;
        }

        // Check if shorter path is a suffix of longer path
        let (shorter, longer) = if seg1.len() < seg2.len() {
            (&seg1[..], &seg2[..])
        } else {
            (&seg2[..], &seg1[..])
        };

        longer.ends_with(shorter)
    }

    fn type_paths_match(&self, impl_path: &syn::TypePath, query_path: &syn::TypePath) -> bool {
        // Compare TypePath structures directly
        // First check if qself matches
        match (&impl_path.qself, &query_path.qself) {
            (None, None) => self.paths_equal(&impl_path.path, &query_path.path),
            (Some(_), Some(_)) => {
                // Both have qself - for now, skip this complex case
                // In a full implementation, we'd recursively compare qself
                false
            }
            _ => false, // One has qself, other doesn't
        }
    }

    fn paths_equal(&self, path1: &syn::Path, path2: &syn::Path) -> bool {
        path1.segments.len() == path2.segments.len()
            && path1
                .segments
                .iter()
                .zip(path2.segments.iter())
                .all(|(seg1, seg2)| seg1.ident == seg2.ident)
        // Note: We're ignoring generic arguments for now - could be enhanced
    }

    fn trait_paths_match(
        &self,
        trait_path: &syn::Path,
        query_segments: &[&syn::PathSegment],
    ) -> bool {
        // Convert query segments to a path for easier comparison
        let mut query_path = syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        };
        for segment in query_segments {
            query_path.segments.push((*segment).clone());
        }

        // Try qualification-aware matching
        self.paths_match_with_qualification(trait_path, &query_path)
    }

    fn path_matches(&self, item_ident: &'ast syn::Ident) -> bool {
        let query_segments: Vec<_> = self
            .query
            .path_suffix
            .path
            .segments
            .iter()
            .map(|seg| &seg.ident)
            .collect();

        // If query is just a single identifier, check if it matches
        if query_segments.len() == 1 {
            return item_ident == query_segments[0];
        }

        // Build the current path from the stack + current item
        let current_path: Vec<_> = self
            .stack
            .iter()
            .map(Self::get_stack_entry_ident)
            .chain(std::iter::once(item_ident))
            .collect();

        // Check if the query path is a suffix of the current path
        (current_path.len() >= query_segments.len())
            && current_path
                .iter()
                .skip(current_path.len() - query_segments.len())
                .zip(query_segments.iter())
                .all(|(current, query)| current == query)
    }
}

pub(crate) fn get_item_ident(item: &syn::Item) -> Option<&syn::Ident> {
    match item {
        syn::Item::Fn(item_fn) => Some(&item_fn.sig.ident),
        syn::Item::Struct(item_struct) => Some(&item_struct.ident),
        syn::Item::Enum(item_enum) => Some(&item_enum.ident),
        syn::Item::Trait(item_trait) => Some(&item_trait.ident),
        syn::Item::Type(item_type) => Some(&item_type.ident),
        syn::Item::Const(item_const) => Some(&item_const.ident),
        syn::Item::Static(item_static) => Some(&item_static.ident),
        syn::Item::Mod(item_mod) => Some(&item_mod.ident),
        syn::Item::Union(item_union) => Some(&item_union.ident),
        syn::Item::TraitAlias(item_trait_alias) => Some(&item_trait_alias.ident),
        // Items without simple identifiers
        syn::Item::Use(_)
        | syn::Item::ExternCrate(_)
        | syn::Item::ForeignMod(_)
        | syn::Item::Impl(_)
        | syn::Item::Macro(_)
        | syn::Item::Verbatim(_)
        | _ => None,
    }
}

pub(crate) fn get_impl_item_ident(item: &syn::ImplItem) -> Option<&syn::Ident> {
    match item {
        syn::ImplItem::Const(impl_item_const) => Some(&impl_item_const.ident),
        syn::ImplItem::Fn(impl_item_fn) => Some(&impl_item_fn.sig.ident),
        syn::ImplItem::Type(impl_item_type) => Some(&impl_item_type.ident),
        syn::ImplItem::Macro(_) | syn::ImplItem::Verbatim(_) => None,
        _ => todo!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use expect_test::{Expect, expect};

    fn check(results: Vec<SearchResult>, expect: Expect) {
        // Create a lossless representation using the SearchResult display implementation
        let result_strings: Vec<String> = results.iter().map(|result| result.to_string()).collect();

        let output = if result_strings.is_empty() {
            "Found 0 items".to_string()
        } else {
            format!(
                "Found {} items:\n{}",
                result_strings.len(),
                result_strings.join("\n")
            )
        };

        expect.assert_eq(&output);
    }

    fn check_string(actual: &str, expect: Expect) {
        expect.assert_eq(actual);
    }

    /// Helper function to create a Query from a string path
    fn make_query(path_str: &str) -> Query {
        let type_path: syn::TypePath = syn::parse_str(path_str).expect("Failed to parse TypePath");
        Query {
            path_suffix: type_path,
        }
    }

    /// Helper function to parse Rust code into a syn::File
    fn parse_code(code: &str) -> syn::File {
        syn::parse_str(code).expect("Failed to parse Rust code")
    }

    #[test]
    fn test_find_top_level_function() {
        let code = r#"
            fn hello() {}
            fn world() {}
            struct MyStruct {}
        "#;
        let file = parse_code(code);
        let query = make_query("hello");
        let results = find(&file, &query);

        // For now, since find() is todo!(), we expect an empty result
        // When implemented, this should find exactly one function
        check(
            results,
            expect![[r#"
                Found 1 items:
                fn hello @ [2:12, 2:25)"#]],
        );
    }

    #[test]
    fn test_find_top_level_struct() {
        let code = r#"
            fn hello() {}
            struct MyStruct {
                field: i32,
            }
            enum MyEnum {}
        "#;
        let file = parse_code(code);
        let query = make_query("MyStruct");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                struct MyStruct @ [3:12, 5:13)"#]],
        );
    }

    #[test]
    fn test_find_nested_module_item() {
        let code = r#"
            mod outer {
                fn helper() {}
                mod inner {
                    fn target_fn() {}
                    struct TargetStruct {}
                }
            }
        "#;
        let file = parse_code(code);
        let query = make_query("outer::inner::target_fn");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                mod outer @ [2:12, 8:13) -> mod inner @ [4:16, 7:17) -> fn target_fn @ [5:20, 5:37)"#]],
        );
    }

    #[test]
    fn test_find_multiple_matches() {
        let code = r#"
            fn test() {}
            mod module1 {
                fn test() {}
            }
            mod module2 {
                fn test() {}
            }
        "#;
        let file = parse_code(code);
        let query = make_query("test");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 3 items:
                fn test @ [2:12, 2:24)
                mod module1 @ [3:12, 5:13) -> fn test @ [4:16, 4:28)
                mod module2 @ [6:12, 8:13) -> fn test @ [7:16, 7:28)"#]],
        );
    }

    #[test]
    fn test_find_no_matches() {
        let code = r#"
            fn hello() {}
            struct MyStruct {}
            mod my_mod {
                fn inner_fn() {}
            }
        "#;
        let file = parse_code(code);
        let query = make_query("nonexistent");
        let results = find(&file, &query);

        check(results, expect!["Found 0 items"]);
        // This should remain 0 even when implemented
    }

    #[test]
    fn test_find_enum_and_variants() {
        let code = r#"
            enum Color {
                Red,
                Green,
                Blue,
            }
            fn process_color() {}
        "#;
        let file = parse_code(code);
        let query = make_query("Color");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                enum Color @ [2:12, 6:13)"#]],
        );
    }

    #[test]
    fn test_find_trait_and_impl() {
        let code = r#"
            trait MyTrait {
                fn method(&self);
            }
            struct MyStruct;
            impl MyTrait for MyStruct {
                fn method(&self) {}
            }
        "#;
        let file = parse_code(code);
        let query = make_query("MyTrait");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                trait MyTrait @ [2:12, 4:13)"#]],
        );
    }

    #[test]
    fn test_find_const_and_static() {
        let code = r#"
            const MAX_SIZE: usize = 100;
            static GLOBAL_VAR: i32 = 42;
            fn regular_function() {}
        "#;
        let file = parse_code(code);
        let query = make_query("MAX_SIZE");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                const MAX_SIZE @ [2:12, 2:40)"#]],
        );
    }

    #[test]
    fn test_find_partial_path_match() {
        let code = r#"
            mod utils {
                mod string_helpers {
                    fn trim_whitespace() {}
                    fn capitalize() {}
                }
                mod math_helpers {
                    fn add() {}
                }
            }
        "#;
        let file = parse_code(code);
        let query = make_query("string_helpers::trim_whitespace");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                mod utils @ [2:12, 10:13) -> mod string_helpers @ [3:16, 6:17) -> fn trim_whitespace @ [4:20, 4:43)"#]],
        );
    }

    #[test]
    fn test_find_type_alias() {
        let code = r#"
            type ResultType<T> = Result<T, Box<dyn std::error::Error>>;
            fn process() -> ResultType<i32> { Ok(42) }
        "#;
        let file = parse_code(code);
        let query = make_query("ResultType");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                type ResultType @ [2:12, 2:71)"#]],
        );
    }

    #[test]
    fn test_find_empty_file() {
        let code = "";
        let file = parse_code(code);
        let query = make_query("anything");
        let results = find(&file, &query);

        check(results, expect!["Found 0 items"]);
        // This should remain 0 even when implemented
    }

    #[test]
    fn test_find_deeply_nested_path() {
        let code = r#"
            mod level1 {
                mod level2 {
                    mod level3 {
                        mod level4 {
                            fn deeply_nested() {}
                        }
                    }
                }
            }
        "#;
        let file = parse_code(code);
        let query = make_query("level1::level2::level3::level4::deeply_nested");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                mod level1 @ [2:12, 10:13) -> mod level2 @ [3:16, 9:17) -> mod level3 @ [4:20, 8:21) -> mod level4 @ [5:24, 7:25) -> fn deeply_nested @ [6:28, 6:49)"#]],
        );
    }

    #[test]
    fn test_find_case_sensitive() {
        let code = r#"
            fn myfunction() {}
            fn MyFunction() {}
            fn MYFUNCTION() {}
        "#;
        let file = parse_code(code);
        let query = make_query("MyFunction");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                fn MyFunction @ [3:12, 3:30)"#]],
        );
    }

    #[test]
    fn test_find_inherent_impl_items() {
        // Test searching for items in inherent impl blocks
        let code = r#"
            struct MyStruct {
                value: i32,
            }
            
            impl MyStruct {
                fn new() -> Self {
                    Self { value: 0 }
                }
                
                fn method(&self) -> i32 {
                    self.value
                }
            }
            
            fn standalone_fn() {}
        "#;
        let file = parse_code(code);

        // Try to find the associated function in the impl block
        let query = make_query("MyStruct::new");
        let results = find(&file, &query);

        // Should find the new function in the MyStruct impl block
        check(
            results,
            expect![[r#"
                Found 1 items:
                impl MyStruct @ [6:12, 14:13) -> fn new @ [7:16, 9:17)"#]],
        );

        // Also try searching for just "new" - this should find the function
        let query_simple = make_query("new");
        let results_simple = find(&file, &query_simple);
        check(
            results_simple,
            expect![[r#"
                Found 1 items:
                impl MyStruct @ [6:12, 14:13) -> fn new @ [7:16, 9:17)"#]],
        );

        // Test finding the method as well
        let query_method = make_query("MyStruct::method");
        let results_method = find(&file, &query_method);
        check(
            results_method,
            expect![[r#"
                Found 1 items:
                impl MyStruct @ [6:12, 14:13) -> fn method @ [11:16, 13:17)"#]],
        );
    }

    #[test]
    fn test_find_trait_impl_items() {
        // Test searching for items in trait impl blocks using TypePath syntax
        let code = r#"
            struct MyStruct {
                value: i32,
            }
            
            trait Display {
                fn fmt(&self) -> String;
            }
            
            impl Display for MyStruct {
                fn fmt(&self) -> String {
                    format!("MyStruct({})", self.value)
                }
            }
            
            impl std::fmt::Debug for MyStruct {
                fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    write!(f, "Debug: {}", self.value)
                }
            }
        "#;
        let file = parse_code(code);

        // Try to find the fmt function in the Display trait impl
        let query = make_query("<MyStruct as Display>::fmt");
        let results = find(&file, &query);

        // Should find the fmt function in the Display trait impl block
        check(
            results,
            expect![[r#"
                Found 1 items:
                impl Display for MyStruct @ [10:12, 14:13) -> fn fmt @ [11:16, 13:17)"#]],
        );

        // Try to find the fmt function in the std::fmt::Debug trait impl
        let query_debug = make_query("<MyStruct as std::fmt::Debug>::fmt");
        let results_debug = find(&file, &query_debug);
        check(
            results_debug,
            expect![[r#"
                Found 1 items:
                impl std::fmt::Debug for MyStruct @ [16:12, 20:13) -> fn fmt @ [17:16, 19:17)"#]],
        );
    }

    #[test]
    fn test_optimization_no_wrong_impl_recursion() {
        // Test that we don't find items in wrong impl blocks
        let code = r#"
            struct MyStruct;
            struct OtherStruct;
            
            trait Display {
                fn fmt(&self) -> String;
            }
            
            trait Debug {
                fn fmt(&self) -> String;
            }
            
            impl Display for MyStruct {
                fn fmt(&self) -> String {
                    "MyStruct Display".to_string()
                }
            }
            
            impl Debug for OtherStruct {
                fn fmt(&self) -> String {
                    "OtherStruct Debug".to_string()
                }
            }
            
            impl MyStruct {
                fn new() -> Self { Self }
            }
        "#;
        let file = parse_code(code);

        // Should only find the fmt in MyStruct's Display impl, not OtherStruct's Debug impl
        let query = make_query("<MyStruct as Display>::fmt");
        let results = find(&file, &query);

        check(
            results,
            expect![[r#"
                Found 1 items:
                impl Display for MyStruct @ [13:12, 17:13) -> fn fmt @ [14:16, 16:17)"#]],
        );
    }

    #[test]
    fn test_result_context_formatting() {
        // Test how Results with context should be formatted
        let mod_item: syn::ItemMod = syn::parse_quote! { mod outer {} };
        let fn_item: syn::Item = syn::parse_quote! { fn target() {} };

        let result_no_context = SearchResult {
            context: vec![],
            found_item: FoundItem::Item(&fn_item),
        };

        let result_with_context = SearchResult {
            context: vec![StackEntry::Module(&mod_item), StackEntry::Module(&mod_item)],
            found_item: FoundItem::Item(&fn_item),
        };

        check_string(
            &result_no_context.to_string(),
            expect!["fn target @ [1:0, 1:0)"],
        );
        check_string(
            &result_with_context.to_string(),
            expect!["mod outer @ [1:0, 1:0) -> mod outer @ [1:0, 1:0) -> fn target @ [1:0, 1:0)"],
        );
    }

    #[test]
    fn test_trait_impl_qualification_mismatch_fully_qualified_query() {
        // Test case where query uses fully qualified trait path but impl uses short path
        let code = r#"
            use std::fmt::Display;
            
            struct MyStruct;
            
            impl Display for MyStruct {
                fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    write!(f, "MyStruct")
                }
            }
        "#;
        let file = parse_code(code);

        // Query with fully qualified trait path should match impl with short path
        let query = make_query("<MyStruct as std::fmt::Display>::fmt");
        let results = find(&file, &query);

        // This should find the fmt function but currently doesn't due to path mismatch
        check(
            results,
            expect![[r#"
                Found 1 items:
                impl Display for MyStruct @ [6:12, 10:13) -> fn fmt @ [7:16, 9:17)"#]],
        );
    }

    #[test]
    fn test_trait_impl_qualification_mismatch_short_query() {
        // Test case where query uses short trait path but impl uses fully qualified path
        let code = r#"
            struct MyStruct;
            
            impl std::fmt::Display for MyStruct {
                fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    write!(f, "MyStruct")
                }
            }
        "#;
        let file = parse_code(code);

        // Query with short trait path should match impl with fully qualified path
        let query = make_query("<MyStruct as Display>::fmt");
        let results = find(&file, &query);

        // This should find the fmt function but currently doesn't due to path mismatch
        check(
            results,
            expect![[r#"
                Found 1 items:
                impl std::fmt::Display for MyStruct @ [4:12, 8:13) -> fn fmt @ [5:16, 7:17)"#]],
        );
    }

    #[test]
    fn test_type_qualification_mismatch() {
        // Test case where type in query has different qualification than in impl
        let code = r#"
            mod mymod {
                pub struct MyStruct;
                
                impl std::fmt::Display for MyStruct {
                    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        write!(f, "MyStruct")
                    }
                }
            }
        "#;
        let file = parse_code(code);

        // Query with qualified type should match impl with unqualified type
        let query = make_query("<mymod::MyStruct as std::fmt::Display>::fmt");
        let results = find(&file, &query);

        // This should find the fmt function but currently doesn't due to type path mismatch
        check(
            results,
            expect![[r#"
                Found 1 items:
                mod mymod @ [2:12, 10:13) -> impl std::fmt::Display for MyStruct @ [5:16, 9:17) -> fn fmt @ [6:20, 8:21)"#]],
        );
    }

    #[test]
    fn test_multiple_qualification_mismatches() {
        // Test case with both type and trait qualification mismatches
        let code = r#"
            use std::fmt::Display;
            
            mod types {
                pub struct MyStruct;
                
                impl Display for MyStruct {
                    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        write!(f, "MyStruct")
                    }
                }
            }
        "#;
        let file = parse_code(code);

        // Query with fully qualified paths should match impl with mixed qualification
        let query = make_query("<types::MyStruct as std::fmt::Display>::fmt");
        let results = find(&file, &query);

        // This should find the fmt function but currently doesn't due to multiple path mismatches
        check(
            results,
            expect![[r#"
                Found 1 items:
                mod types @ [4:12, 12:13) -> impl Display for MyStruct @ [7:16, 11:17) -> fn fmt @ [8:20, 10:21)"#]],
        );
    }

    #[test]
    fn test_use_statement_expansion() {
        // Test that use statements are properly tracked and expanded
        let code = r#"
            use std::fmt;
            use std::collections::HashMap as Map;
            
            struct MyStruct;
            
            impl fmt::Display for MyStruct {
                fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    write!(f, "MyStruct")
                }
            }
            
            impl MyStruct {
                fn get_map() -> Map<String, i32> {
                    Map::new()
                }
            }
        "#;
        let file = parse_code(code);

        // Query with fully qualified path should match impl with use-shortened path
        let query1 = make_query("<MyStruct as std::fmt::Display>::fmt");
        let results1 = find(&file, &query1);
        check(
            results1,
            expect![[r#"
                Found 1 items:
                impl fmt::Display for MyStruct @ [7:12, 11:13) -> fn fmt @ [8:16, 10:17)"#]],
        );

        // Query with alias should work for method
        let query2 = make_query("get_map");
        let results2 = find(&file, &query2);
        check(
            results2,
            expect![[r#"
                Found 1 items:
                impl MyStruct @ [13:12, 17:13) -> fn get_map @ [14:16, 16:17)"#]],
        );
    }

    #[test]
    fn test_use_statement_scoping_violation() {
        // Test that use statements from different modules are incorrectly treated as in scope
        let code = r#"
            mod module_a {
                use std::fmt::Display;
                
                struct MyStruct;
                
                impl Display for MyStruct {
                }
            }
            
            mod module_b {
                struct OtherStruct;
                trait Display {
                }
                
                // This impl uses Display
                // but the query uses std::fmt::Display (short form)
                // The use statement from module_a should NOT be in scope here
                impl Display for OtherStruct {
                }
            }
        "#;
        let file = parse_code(code);

        // This query should NOT match the impl in module_b because the
        // "use std::fmt::Display" from module_a should not be in scope in module_b
        let query = make_query("<module_b::OtherStruct as std::fmt::Display>::fmt");
        let results = find(&file, &query);

        // This should find 0 items because Display is not in scope in module_b
        // But due to the bug, it will incorrectly find 1 item
        check(
            results,
            expect![[r#"
            Found 0 items"#]],
        );
    }

    #[test]
    fn test_span_with_unicode_columns() {
        // Ensure columns are byte-based by inserting a multi-byte Unicode char before the item
        // "😀" is 4 bytes in UTF-8; placed inside a comment before 'fn' on the same line
        let code = r#"
            /*😀*/ fn target() {}
        "#;
        let file = parse_code(code);
        let query = make_query("target");
        let results = find(&file, &query);

        // Note: With in-memory parsing, columns reflect character positions; the emoji counts as 1 column.
        // Indent = 12, comment cols = 2 (/*) + 1 (😀) + 2 (*/) + 1 (space) = 6; start = 18
        // "fn target() {}" length = 14; end = 18 + 14 = 32
        check(
            results,
            expect![[r#"
Found 1 items:
fn target @ [2:18, 2:32)"#]],
        );
    }

    #[test]
    fn test_span_with_crlf_line_endings() {
        // Ensure CRLF newlines are handled (line counts correct; columns reset per line)
        let code = "            fn a() {}\r\n            fn b() {}\r\n";
        let file = parse_code(code);
        let query = make_query("b");
        let results = find(&file, &query);

        // 'b' is on the second line; 12-space indent -> start column 12; "fn b() {}" length = 9; end = 21
        check(
            results,
            expect![[r#"
                Found 1 items:
                fn b @ [2:12, 2:21)"#]],
        );
    }
}
