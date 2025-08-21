use syn::visit::Visit;

mod display;

/// Find all items with paths matching the given query.
pub fn find<'ast>(f: &'ast syn::File, query: &Query) -> Vec<SearchResult<'ast>> {
    let mut visitor = SearchVisitor {
        stack: Vec::new(),
        query,
        results: Vec::new(),
    };
    
    visitor.visit_file(f);
    visitor.results
}

pub struct Query {
    /// Must be a simple path; angle-bracketed or parenthesized generic arguments are ignored.
    path_suffix: syn::Path
}

pub struct SearchResult<'ast> {
    context: Vec<StackEntry<'ast>>,
    item: &'ast syn::Item,
}

struct SearchVisitor<'a, 'ast> {
    stack: Vec<StackEntry<'ast>>,
    query: &'a Query,
    results: Vec<SearchResult<'ast>>
}

#[derive(Clone)]
struct StackEntry<'ast> {
    item_mod: &'ast syn::ItemMod,
}

impl<'a, 'ast> Visit<'ast> for SearchVisitor<'a, 'ast> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        // Check if this item matches our query
        if self.item_matches(item) {
            let result = SearchResult {
                context: self.stack.clone(),
                item,
            };
            self.results.push(result);
        }

        // Continue with default visiting behavior
        syn::visit::visit_item(self, item);
    }

    fn visit_item_mod(&mut self, item_mod: &'ast syn::ItemMod) {
        // Push this module to the stack
        let stack_entry = StackEntry { 
            item_mod
        };
        self.stack.push(stack_entry);
        
        // Continue with default visiting behavior
        syn::visit::visit_item_mod(self, item_mod);
        
        // Pop the module from the stack
        self.stack.pop();
    }
}

impl<'a, 'ast> SearchVisitor<'a, 'ast> {
    fn item_matches(&self, item: &syn::Item) -> bool {
        // Get the identifier from the item
        let item_ident = match item {
            syn::Item::Fn(item_fn) => &item_fn.sig.ident,
            syn::Item::Struct(item_struct) => &item_struct.ident,
            syn::Item::Enum(item_enum) => &item_enum.ident,
            syn::Item::Trait(item_trait) => &item_trait.ident,
            syn::Item::Type(item_type) => &item_type.ident,
            syn::Item::Const(item_const) => &item_const.ident,
            syn::Item::Static(item_static) => &item_static.ident,
            syn::Item::Mod(item_mod) => &item_mod.ident,
            syn::Item::Union(item_union) => &item_union.ident,
            syn::Item::Use(_) => return false, // Use items don't have simple identifiers
            syn::Item::ExternCrate(_) => return false,
            syn::Item::ForeignMod(_) => return false,
            syn::Item::Impl(_) => return false, // Impl blocks don't have simple identifiers
            syn::Item::Macro(_) => return false,
            syn::Item::TraitAlias(item_trait_alias) => &item_trait_alias.ident,
            syn::Item::Verbatim(_) => return false,
            _ => return false,
        };

        // Check if the query path matches
        self.path_matches(item_ident)
    }

    fn path_matches(&self, item_ident: &syn::Ident) -> bool {
        let query_segments: Vec<String> = self.query.path_suffix.segments.iter()
            .map(|seg| seg.ident.to_string())
            .collect();

        // If query is just a single identifier, check if it matches
        if query_segments.len() == 1 {
            return item_ident.to_string() == query_segments[0];
        }

        // Build the current path from the stack + current item
        let mut current_path = Vec::new();
        for stack_entry in &self.stack {
            current_path.push(stack_entry.item_mod.ident.to_string());
        }
        current_path.push(item_ident.to_string());

        // Check if the query path is a suffix of the current path
        if current_path.len() < query_segments.len() {
            return false;
        }

        let start_index = current_path.len() - query_segments.len();
        for (i, query_segment) in query_segments.iter().enumerate() {
            if current_path[start_index + i] != *query_segment {
                return false;
            }
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use expect_test::{expect, Expect};

    fn check(results: Vec<SearchResult>, expect: Expect) {
        // Create a lossless representation using the SearchResult display implementation
        let result_strings: Vec<String> = results.iter().map(|result| {
            result.to_string()
        }).collect();
        
        let output = if result_strings.is_empty() {
            "Found 0 items".to_string()
        } else {
            format!("Found {} items:\n{}", result_strings.len(), result_strings.join("\n"))
        };
        
        expect.assert_eq(&output);
    }

    fn check_string(actual: &str, expect: Expect) {
        expect.assert_eq(actual);
    }

    /// Helper function to create a Query from a string path
    fn make_query(path_str: &str) -> Query {
        let path: syn::Path = syn::parse_str(path_str).expect("Failed to parse path");
        Query { path_suffix: path }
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
        check(results, expect![[r#"
            Found 1 items:
            fn @ [2:12, 2:25)"#]]);
        
        // TODO: When find() is implemented, update this test to expect:
        // "Found 1 items:\nfn @ [line:col, line:col)"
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
        
        check(results, expect![[r#"
            Found 1 items:
            struct @ [3:12, 5:13)"#]]);
        // TODO: When implemented, should find MyStruct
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
        
        check(results, expect![[r#"
            Found 1 items:
            mod @ [2:12, 8:13) -> mod @ [4:16, 7:17) -> fn @ [5:20, 5:37)"#]]);
        // TODO: When implemented, should find target_fn with context [outer, inner]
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
        
        check(results, expect![[r#"
            Found 3 items:
            fn @ [2:12, 2:24)
            mod @ [3:12, 5:13) -> fn @ [4:16, 4:28)
            mod @ [6:12, 8:13) -> fn @ [7:16, 7:28)"#]]);
        // TODO: When implemented, should find all three test functions with different contexts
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
        
        check(results, expect![[r#"
            Found 1 items:
            enum @ [2:12, 6:13)"#]]);
        // TODO: When implemented, should find Color enum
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
        
        check(results, expect![[r#"
            Found 1 items:
            trait @ [2:12, 4:13)"#]]);
        // TODO: When implemented, should find MyTrait trait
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
        
        check(results, expect![[r#"
            Found 1 items:
            const @ [2:12, 2:40)"#]]);
        // TODO: When implemented, should find MAX_SIZE const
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
        
        check(results, expect![[r#"
            Found 1 items:
            mod @ [2:12, 10:13) -> mod @ [3:16, 6:17) -> fn @ [4:20, 4:43)"#]]);
        // TODO: When implemented, should find trim_whitespace with context [utils, string_helpers]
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
        
        check(results, expect![[r#"
            Found 1 items:
            type @ [2:12, 2:71)"#]]);
        // TODO: When implemented, should find ResultType type alias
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
        
        check(results, expect![[r#"
            Found 1 items:
            mod @ [2:12, 10:13) -> mod @ [3:16, 9:17) -> mod @ [4:20, 8:21) -> mod @ [5:24, 7:25) -> fn @ [6:28, 6:49)"#]]);
        // TODO: When implemented, should find deeply_nested with context [level1, level2, level3, level4]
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
        
        check(results, expect![[r#"
            Found 1 items:
            fn @ [3:12, 3:30)"#]]);
        // TODO: When implemented, should find only MyFunction (case-sensitive match)
    }

    #[test]
    fn test_result_context_formatting() {
        // Test how Results with context should be formatted
        let mod_item: syn::ItemMod = syn::parse_quote! { mod outer {} };
        let fn_item: syn::Item = syn::parse_quote! { fn target() {} };
        
        let result_no_context = SearchResult {
            context: vec![],
            item: &fn_item,
        };
        
        let result_with_context = SearchResult {
            context: vec![
                StackEntry { item_mod: &mod_item },
                StackEntry { item_mod: &mod_item },
            ],
            item: &fn_item,
        };
        
        check_string(&result_no_context.to_string(), expect!["fn @ [1:0, 1:0)"]);
        check_string(&result_with_context.to_string(), expect!["mod @ [1:0, 1:0) -> mod @ [1:0, 1:0) -> fn @ [1:0, 1:0)"]);
    }
}
