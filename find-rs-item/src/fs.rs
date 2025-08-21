use std::collections::HashMap;

use bumpalo::Bump;

use crate::{Query, SearchResult};

/// Search for items matching a query in all Rust files at a specific git ref, 
/// recursively within the given glob pattern.
/// 
/// Globs are matched assuming the CWD is the repo root.
/// 
/// Parse errors are handled by ignoring the invalid file.
/// 
/// Ordering of results is alphabetical by file, then in order of occurrence in the file.
pub fn fs_find_at_ref<'repo: 'request, 'request>(repo_arena: &'repo Bump, repo: impl Workspace<'repo, 'request>, git_ref: &str, glob: &glob::Pattern, query: &Query) -> Result<Vec<FsSearchResult<'repo>>, FindAtRefError> {
    let results = fs_find_impl(
        repo_arena,
        glob,
        query,
        || repo.tracked_files_at_ref(repo_arena, git_ref),
        |path| repo.file_contents_at_ref(repo_arena, git_ref, path),
    );
    
    Ok(results)
}

/// Search for items matching a query in all Rust files in the current worktree,
/// recursively within the given glob pattern.
pub fn fs_find_in_worktree<'repo: 'request, 'request>(req_arena: &'request Bump, repo: impl Workspace<'repo, 'request>, glob: &glob::Pattern, query: &Query) -> Result<Vec<FsSearchResult<'request>>, FindInWorktreeError> {
    let results = fs_find_impl(
        req_arena,
        glob,
        query,
        || repo.tracked_files_in_worktree(req_arena),
        |path| repo.file_contents_in_worktree(req_arena, path),
    );
    
    Ok(results)
}

/// Generic helper function for filesystem search operations.
/// Takes closures to abstract over different file retrieval strategies.
fn fs_find_impl<'arena, GetFiles, GetContent>(
    arena: &'arena Bump,
    glob: &glob::Pattern,
    query: &Query,
    get_files: GetFiles,
    get_content: GetContent,
) -> Vec<FsSearchResult<'arena>>
where
    GetFiles: FnOnce() -> &'arena [std::path::PathBuf],
    GetContent: Fn(&std::path::Path) -> &'arena str,
{
    let mut results = Vec::new();
    
    let tracked_files = get_files();
    
    // Create a closure that can access file content for Cargo.toml parsing
    let file_content_getter = |path: &std::path::Path| -> Option<&str> {
        // Check if this path is in our tracked files and get its content
        if tracked_files.iter().any(|p| p == path) {
            Some(get_content(path))
        } else {
            None
        }
    };
    
    for file_path in tracked_files {
        // Check if file matches the glob pattern and is a Rust file
        if !glob.matches_path(file_path) {
            continue;
        }
        if file_path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }

        // Get the specific file content using the path
        let file_content = get_content(file_path);
        
        // Parse the specific file content
        if let Ok(parsed_file) = syn::parse_file(file_content) {
            // Allocate the parsed file in the arena
            let parsed = arena.alloc(parsed_file);
            
            // Build workspace context BEFORE searching
            let mut initial_context = Vec::new();
            
            // Add crate context if we can determine it
            if let Some(crate_ident) = crate_snake_case_ident_enhanced(file_path, &file_content_getter) {
                // Allocate the crate identifier in the arena
                let crate_ident_ref = arena.alloc(crate_ident);
                let crate_entry = crate::StackEntry::Crate { snake_name: crate_ident_ref };
                initial_context.push(crate_entry);
            }
            
            // Add file module context if this file creates a module (None for lib.rs and mod.rs)
            if let Some(mod_ident) = mod_snake_case_ident_simple(file_path) {
                let mod_ident_ref = arena.alloc(mod_ident);
                let file_entry = crate::StackEntry::FileModule { snake_name: mod_ident_ref };
                initial_context.push(file_entry);
            }
            
            // Search within the parsed file WITH the context already set
            let search_results = crate::find_with_context(parsed, query, initial_context);
            
            if !search_results.is_empty() {
                results.push(FsSearchResult {
                    file: file_path.clone(),
                    results: search_results,
                });
            }
        }
    }    // Sort results alphabetically by file path
    results.sort_by(|a, b| a.file.cmp(&b.file));
    
    results
}

#[derive(Debug)]
pub struct FindAtRefError {
    // todo: fill out using thiserror
}

#[derive(Debug)]
pub struct FindInWorktreeError {
    // todo: fill out using thiserror
}

/// Results from searching a single file, containing the file path and all matching items found.
pub struct FsSearchResult<'ast> {
    pub file: std::path::PathBuf,
    pub results: Vec<SearchResult<'ast>>
}

impl<'ast> std::fmt::Display for FsSearchResult<'ast> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:", self.file.display())?;
        for result in &self.results {
            write!(f, "\n  {}", result)?;
        }
        Ok(())
    }
}

/// Determine the snake_case crate name identifier for a given file or directory,
/// typically derived from Cargo.toml or directory name.
pub fn crate_snake_case_ident<'repo: 'request, 'request>(_repo: impl Workspace<'repo, 'request>, file_or_directory: &std::path::Path, _git_ref: MaybeGitRef<'request>) -> Option<syn::Ident> {
    // Look for the crate root by finding the parent of src directory
    let mut current = file_or_directory;
    
    // Walk up to find the src directory
    while let Some(parent) = current.parent() {
        if current.file_name()? == "src" {
            // Found src directory, the parent should be the crate root
            if let Some(crate_name) = parent.file_name()?.to_str() {
                let ident_name = crate_name.replace("-", "_"); // Convert kebab-case to snake_case
                return syn::Ident::new(&ident_name, proc_macro2::Span::call_site()).into();
            }
        }
        current = parent;
    }
    
    // No fallback - if we can't determine it, return None
    None
}

/// Simple crate name discovery that checks for Cargo.toml or falls back to directory name
fn crate_snake_case_ident_enhanced<'a>(
    file_path: &std::path::Path,
    get_file_content: &dyn Fn(&std::path::Path) -> Option<&'a str>
) -> Option<syn::Ident> {
    let mut current = file_path;
    
    // Walk up from the file path to find the src directory and then look for Cargo.toml
    while let Some(parent) = current.parent() {
        if current.file_name() == Some(std::ffi::OsStr::new("src")) {
            // Found src directory, look for Cargo.toml in the parent directory
            let cargo_toml_path = parent.join("Cargo.toml");
            
            // Try to get the Cargo.toml content
            if let Some(cargo_toml_content) = get_file_content(&cargo_toml_path) {
                // Parse the TOML to extract the crate name
                if let Ok(parsed_toml) = toml::from_str::<toml::Table>(cargo_toml_content) {
                    if let Some(package) = parsed_toml.get("package") {
                        if let Some(name) = package.get("name") {
                            if let Some(crate_name) = name.as_str() {
                                let ident_name = crate_name.replace("-", "_");
                                return Some(syn::Ident::new(&ident_name, proc_macro2::Span::call_site()));
                            }
                        }
                    }
                }
            }
            
            // Fallback to directory name if Cargo.toml parsing fails
            if let Some(crate_name) = parent.file_name().and_then(|s| s.to_str()) {
                if !crate_name.is_empty() {
                    let ident_name = crate_name.replace("-", "_");
                    return Some(syn::Ident::new(&ident_name, proc_macro2::Span::call_site()));
                }
            }
        }
        current = parent;
    }
    
    None
}
/// Determine the snake_case module name identifier for a given file or directory,
/// based on file/directory naming conventions.
pub fn mod_snake_case_ident<'repo: 'request, 'request>(_repo: impl Workspace<'repo, 'request>, file_or_directory: &std::path::Path, _git_ref: MaybeGitRef<'request>) -> Option<syn::Ident> {
    mod_snake_case_ident_simple(file_or_directory)
}

/// Simple version that doesn't require workspace parameter
fn mod_snake_case_ident_simple(file_or_directory: &std::path::Path) -> Option<syn::Ident> {
    // Handle Rust module conventions:
    // - lib.rs represents the crate root module, not a new module
    // - mod.rs represents the parent directory module, not a new module  
    // - other .rs files create modules named after the file
    // - subdirectories of src create modules
    
    let file_name = file_or_directory.file_name()?.to_str()?;
    
    // Special cases: lib.rs and mod.rs don't create new modules
    if file_name == "lib.rs" || file_name == "mod.rs" {
        // lib.rs and mod.rs don't create module entries in the context
        return None;
    }
    
    // For regular .rs files, use the file stem as the module name
    if file_name.ends_with(".rs") {
        let stem = &file_name[..file_name.len() - 3]; // Remove .rs extension
        let ident_name = stem.replace("-", "_"); // Convert kebab-case to snake_case
        return Some(syn::Ident::new(&ident_name, proc_macro2::Span::call_site()));
    }
    
    // For directories, use the directory name as module name
    if file_or_directory.is_dir() {
        let dir_name = file_name.replace("-", "_");
        return Some(syn::Ident::new(&dir_name, proc_macro2::Span::call_site()));
    }
    
    None
}

/// Abstraction over filesystem access, supporting both historical git refs and current worktree.
/// Uses arena allocation for efficient memory management of file contents.
pub trait Workspace<'repo: 'request, 'request> {
    /// Get list of tracked files at a specific git ref, allocated in the repo arena.]
    /// 
    /// Files are given relative to the repo root.
    fn tracked_files_at_ref(&self, arena: &'repo Bump, git_ref: &str) -> &'repo [std::path::PathBuf];
    /// Get file contents at a specific git ref, allocated in the repo arena.
    fn file_contents_at_ref(&self, arena: &'repo Bump, git_ref: &str, path: &std::path::Path) -> &'repo str;
    /// Get list of tracked files in current worktree, allocated in the request arena.
    /// 
    /// Files are given relative to the repo root.
    fn tracked_files_in_worktree(&self, arena: &'request Bump) -> &'request [std::path::PathBuf];
    /// Get file contents in current worktree, allocated in the request arena.
    fn file_contents_in_worktree(&self, arena: &'request Bump, path: &std::path::Path) -> &'request str;
}

/// Represents either a specific git ref or the current worktree state.
pub enum MaybeGitRef<'a> {
    GitRef(&'a str),
    CurrentWorktree,
}

/// Cache of historical filesystem states, keyed by git commit hash.
#[derive(Default)]
struct History<'a> {
    commits: HashMap<String, &'a FsState<'a>>,
}

/// Snapshot of filesystem state with cached file contents.
#[derive(Default)]
struct FsState<'a> {
    cached_files: HashMap<std::path::PathBuf, &'a str>
}

/// In-memory workspace implementation with separated current state and historical cache.
#[derive(Default)]
struct InMemoryWorkspace<'repo, 'request> {
    current_state: FsState<'request>,
    cached_files: History<'repo>,
}

/// Physical workspace backed by actual filesystem, with in-memory caching.
pub struct PhysicalWorkspace<'repo, 'request> {
    repo_root: std::path::PathBuf,
    cache: InMemoryWorkspace<'repo, 'request>,
}

/// Mock workspace for testing, wrapping an in-memory implementation.
struct MockWorkspace<'repo, 'request>(InMemoryWorkspace<'repo, 'request>);

impl<'repo> PhysicalWorkspace<'repo, 'static> {
    /// Create a new physical workspace rooted at the given directory.
    fn new(repo_root: std::path::PathBuf) -> Self {
        Self { repo_root, cache: Default::default() }
    }
}

impl<'repo, 'request> PhysicalWorkspace<'repo, 'request> {
    /// Execute a function with a nested request scope, preserving repository-level cache.
    /// Returns both the updated workspace and the function result.
    fn with_request<'subrequest, F: FnOnce(&PhysicalWorkspace<'repo, 'subrequest>) -> T, T>(self, f: F) -> (Self, T) {
        let nested = PhysicalWorkspace {
            repo_root: self.repo_root,
            cache: InMemoryWorkspace { current_state: FsState::default(), cached_files: self.cache.cached_files }
        };
        let t = f(&nested);
        (PhysicalWorkspace {
            repo_root: nested.repo_root,
            cache: InMemoryWorkspace { current_state: self.cache.current_state, cached_files: nested.cache.cached_files }
        }, t)
    }
}

impl<'repo: 'request, 'request> Workspace<'repo, 'request> for MockWorkspace<'repo, 'request> {
    fn tracked_files_at_ref(&self, arena: &'repo Bump, git_ref: &str) -> &'repo [std::path::PathBuf] {
        if let Some(state) = self.0.cached_files.commits.get(git_ref) {
            let paths: Vec<_> = state.cached_files.keys().cloned().collect();
            arena.alloc_slice_fill_iter(paths)
        } else {
            arena.alloc_slice_fill_iter(std::iter::empty())
        }
    }

    fn file_contents_at_ref(&self, arena: &'repo Bump, git_ref: &str, path: &std::path::Path) -> &'repo str {
        if let Some(state) = self.0.cached_files.commits.get(git_ref) {
            if let Some(content) = state.cached_files.get(path) {
                arena.alloc_str(content)
            } else {
                arena.alloc_str("")
            }
        } else {
            arena.alloc_str("")
        }
    }

    fn tracked_files_in_worktree(&self, arena: &'request Bump) -> &'request [std::path::PathBuf] {
        let paths: Vec<_> = self.0.current_state.cached_files.keys().cloned().collect();
        arena.alloc_slice_fill_iter(paths)
    }

    fn file_contents_in_worktree(&self, arena: &'request Bump, path: &std::path::Path) -> &'request str {
        if let Some(content) = self.0.current_state.cached_files.get(path) {
            arena.alloc_str(content)
        } else {
            arena.alloc_str("")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use expect_test::{expect, Expect};

    fn check(results: Vec<FsSearchResult>, expect: Expect) {
        // Create a lossless representation using the FsSearchResult display implementation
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

    /// Create a minimal MockWorkspace with a single Rust file in the current worktree.
    fn create_simple_workspace<'repo, 'request>(
        _repo_arena: &'repo Bump, 
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // Add Cargo.toml
        current_state.cached_files.insert(
            PathBuf::from("Cargo.toml"),
            request_arena.alloc_str(r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        // Add src/lib.rs
        current_state.cached_files.insert(
            PathBuf::from("src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct MyStruct {
    pub value: i32,
}

impl MyStruct {
    pub fn new(value: i32) -> Self {
        Self { value }
    }
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    /// Create a MockWorkspace with both current worktree and historical git ref data.
    fn create_workspace_with_history<'repo, 'request>(
        repo_arena: &'repo Bump,
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        // Current worktree state
        let mut current_state = FsState::default();
        
        // Add Cargo.toml to current state
        current_state.cached_files.insert(
            PathBuf::from("Cargo.toml"),
            request_arena.alloc_str(r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        current_state.cached_files.insert(
            PathBuf::from("src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct MyStruct {
    pub value: i32,
    pub name: String,  // Added in current version
}

impl MyStruct {
    pub fn new(value: i32, name: String) -> Self {
        Self { value, name }
    }
}
"#)
        );

        // Historical state
        let mut old_state = FsState::default();
        
        // Add Cargo.toml to historical state
        old_state.cached_files.insert(
            PathBuf::from("Cargo.toml"),
            repo_arena.alloc_str(r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        old_state.cached_files.insert(
            PathBuf::from("src/lib.rs"),
            repo_arena.alloc_str(r#"
pub struct MyStruct {
    pub value: i32,
}

impl MyStruct {
    pub fn new(value: i32) -> Self {
        Self { value }
    }
}
"#)
        );

        let mut history = History::default();
        history.commits.insert("abc123".to_string(), repo_arena.alloc(old_state));

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: history,
        })
    }

    /// Create a multi-file workspace with modules.
    fn create_multi_file_workspace<'repo, 'request>(
        _repo_arena: &'repo Bump,
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // Add Cargo.toml
        current_state.cached_files.insert(
            PathBuf::from("Cargo.toml"),
            request_arena.alloc_str(r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        current_state.cached_files.insert(
            PathBuf::from("src/lib.rs"),
            request_arena.alloc_str(r#"
pub mod utils;
pub mod models;

pub use models::User;
"#)
        );

        current_state.cached_files.insert(
            PathBuf::from("src/utils.rs"),
            request_arena.alloc_str(r#"
pub fn helper_function() -> String {
    "helper".to_string()
}
"#)
        );

        current_state.cached_files.insert(
            PathBuf::from("src/models.rs"),
            request_arena.alloc_str(r#"
pub struct User {
    pub id: u64,
    pub name: String,
}

impl User {
    pub fn new(id: u64, name: String) -> Self {
        Self { id, name }
    }
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    #[test]
    fn test_fs_find_in_worktree_basic() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_simple_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_at_ref_historical() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_at_ref(
            &repo_arena,
            workspace,
            "abc123",
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_multi_file() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("User").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]]);
    }

    #[test]
    fn test_fs_find_no_matches() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_simple_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("NonExistentType").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect!["Found 0 items"]);
    }

    #[test]
    fn test_fs_find_at_ref_nonexistent_git_ref() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_at_ref(
            &repo_arena,
            workspace,
            "nonexistent_ref", // This ref doesn't exist in our test data
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect!["Found 0 items"]);
    }

    #[test]
    fn test_fs_find_glob_pattern_filtering() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("User").unwrap()
        };
        
        // Test specific file pattern matching
        let specific_pattern = glob::Pattern::new("src/models.rs").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &specific_pattern,
            &query
        ).unwrap();
        
        check(results, expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]]);
    }

    /// Create a workspace with no Cargo.toml file to test directory name fallback
    fn create_workspace_no_cargo_toml<'repo, 'request>(
        _repo_arena: &'repo Bump, 
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // No Cargo.toml file - should fall back to directory name "rs_mcp"
        current_state.cached_files.insert(
            PathBuf::from("rs_mcp/src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct FallbackStruct {
    pub value: i32,
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    /// Create a workspace with malformed Cargo.toml to test fallback
    fn create_workspace_malformed_cargo_toml<'repo, 'request>(
        _repo_arena: &'repo Bump, 
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // Malformed Cargo.toml - should fall back to directory name "rs_mcp"
        current_state.cached_files.insert(
            PathBuf::from("rs_mcp/Cargo.toml"),
            request_arena.alloc_str(r#"[package
name = "broken-toml
version = 0.1.0"#) // Missing closing bracket and quotes
        );
        
        current_state.cached_files.insert(
            PathBuf::from("rs_mcp/src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct MalformedStruct {
    pub value: i32,
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    /// Create a workspace with Cargo.toml missing package.name to test fallback
    fn create_workspace_no_package_name<'repo, 'request>(
        _repo_arena: &'repo Bump, 
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // Cargo.toml without package.name - should fall back to directory name "rs_mcp"
        current_state.cached_files.insert(
            PathBuf::from("rs_mcp/Cargo.toml"),
            request_arena.alloc_str(r#"[package]
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        current_state.cached_files.insert(
            PathBuf::from("rs_mcp/src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct NoNameStruct {
    pub value: i32,
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    /// Create a workspace with kebab-case package name to test conversion
    fn create_workspace_kebab_case_name<'repo, 'request>(
        _repo_arena: &'repo Bump, 
        request_arena: &'request Bump
    ) -> MockWorkspace<'repo, 'request> {
        let mut current_state = FsState::default();
        
        // Cargo.toml with kebab-case name - should convert to snake_case
        current_state.cached_files.insert(
            PathBuf::from("Cargo.toml"),
            request_arena.alloc_str(r#"[package]
name = "kebab-case-crate"
version = "0.1.0"
edition = "2021"

[dependencies]
"#)
        );
        
        current_state.cached_files.insert(
            PathBuf::from("src/lib.rs"),
            request_arena.alloc_str(r#"
pub struct KebabStruct {
    pub value: i32,
}
"#)
        );

        MockWorkspace(InMemoryWorkspace {
            current_state,
            cached_files: History::default(),
        })
    }

    #[test]
    fn test_fs_find_fallback_no_cargo_toml() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_no_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::FallbackStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // Should fall back to directory name "rs_mcp" when no Cargo.toml
        check(results, expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct FallbackStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_fallback_dependency_on_crate_name() {
        // This test demonstrates that the fallback is actually necessary
        // When searching with just the struct name, it works without fallback
        // But when searching with crate prefix, fallback is essential
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_no_cargo_toml(&repo_arena, &request_arena);
        
        // Query without crate prefix - should work regardless
        let query_simple = crate::Query {
            path_suffix: syn::parse_str("FallbackStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results_simple = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query_simple
        ).unwrap();
        
        // This should find the struct
        assert_eq!(results_simple.len(), 1);
        assert_eq!(results_simple[0].results.len(), 1);
        
        // Query with crate prefix - requires fallback to work
        let workspace2 = create_workspace_no_cargo_toml(&repo_arena, &request_arena);
        let query_prefixed = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::FallbackStruct").unwrap()
        };
        
        let results_prefixed = fs_find_in_worktree(
            &request_arena,
            workspace2,
            &search_pattern,
            &query_prefixed
        ).unwrap();
        
        // This should also find the struct, but only if fallback worked
        assert_eq!(results_prefixed.len(), 1);
        assert_eq!(results_prefixed[0].results.len(), 1);
        
        // Both should have crate context
        assert_eq!(results_simple[0].results[0].context.len(), 1);
        assert_eq!(results_prefixed[0].results[0].context.len(), 1);
    }

    #[test]
    fn test_fs_find_fallback_malformed_cargo_toml() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_malformed_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::MalformedStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // Should fall back to directory name "rs_mcp" when Cargo.toml is malformed
        check(results, expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct MalformedStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_fallback_no_package_name() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_no_package_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::NoNameStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // Should fall back to directory name "rs_mcp" when package.name is missing
        check(results, expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct NoNameStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_kebab_case_conversion() {
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_workspace_kebab_case_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("KebabStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // Should convert kebab-case to snake_case
        check(results, expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate kebab_case_crate @ [1:0, 1:0) -> struct KebabStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_with_crate_prefix() {
        // This test demonstrates that searching for a crate-prefixed path works correctly
        // now that the crate context is injected BEFORE the search, not after
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_simple_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // This now correctly finds the struct when searching with crate prefix
        check(results, expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]]);
    }

    #[test] 
    fn test_fs_find_with_module_prefix() {
        // This test demonstrates that searching for a module-prefixed path works correctly
        // now that the module context is injected BEFORE the search, not after
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::models::User").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // This now correctly finds the struct when searching with full crate+module prefix
        check(results, expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]]);
    }

    #[test]
    fn test_fs_find_partial_vs_full_paths() {
        // This test demonstrates that both partial and full paths work correctly now
        let repo_arena = Bump::new();
        let request_arena = Bump::new();
        
        // Test 1: Just the item name should still work
        let workspace1 = create_multi_file_workspace(&repo_arena, &request_arena);
        let query_item_only = crate::Query {
            path_suffix: syn::parse_str("User").unwrap()
        };
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results_item_only = fs_find_in_worktree(
            &request_arena,
            workspace1,
            &search_pattern,
            &query_item_only
        ).unwrap();
        
        // Test 2: Module-qualified path should work
        let workspace2 = create_multi_file_workspace(&repo_arena, &request_arena);
        let query_module_qualified = crate::Query {
            path_suffix: syn::parse_str("models::User").unwrap()
        };
        let results_module_qualified = fs_find_in_worktree(
            &request_arena,
            workspace2,
            &search_pattern,
            &query_module_qualified
        ).unwrap();
        
        // Test 3: Fully-qualified path should work
        let workspace3 = create_multi_file_workspace(&repo_arena, &request_arena);
        let query_fully_qualified = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::models::User").unwrap()
        };
        let results_fully_qualified = fs_find_in_worktree(
            &request_arena,
            workspace3,
            &search_pattern,
            &query_fully_qualified
        ).unwrap();
        
        // All three approaches should find the same item
        assert_eq!(results_item_only.len(), 1);
        assert_eq!(results_module_qualified.len(), 1);
        assert_eq!(results_fully_qualified.len(), 1);
        
        // And they should all have the same full context in the results
        let expected_context_len = 2; // crate + module
        assert_eq!(results_item_only[0].results[0].context.len(), expected_context_len);
        assert_eq!(results_module_qualified[0].results[0].context.len(), expected_context_len);
        assert_eq!(results_fully_qualified[0].results[0].context.len(), expected_context_len);
    }
}

/* BEHAVIORAL AMBIGUITIES TO RESOLVE:

1. **Path filtering scope**: When given a search_path like "src", should fs_find_* functions:
   - Only search files whose paths start with "src/"?
   - Search all files but filter results to only those in "src/"?
   - Use search_path as a hint for performance but return all matches?

   Addressed in doc comments.

2. **File extension handling**: Should the functions:
   - Only search .rs files?
   - Search all text files?
   - Have configurable file extension filters?

   Addressed in doc comments.

3. **Arena lifetime management**: When fs_find_at_ref and fs_find_in_worktree allocate results:
   - Should the results reference the arena-allocated file contents directly?
   - Should they copy strings to avoid lifetime issues?
   - How should errors in parsing be handled vs arena allocation failures?

   Avoid copying stuff when possible. Allocate strings, ASTs etc. once in the appropriate arena, which will all be reclaimed at once when the request ends or when the system decides to destroy and re-create the cache.

4. **Git ref resolution**: For fs_find_at_ref:
   - Should invalid git refs return empty results or error?
   - Should it handle branch names, commit hashes, tags equally?
   - What happens with uncommitted changes in the working directory?

   Addressed in updates to the signature.

5. **Search result ordering**: Should results be:
   - Ordered by file path alphabetically?
   - Ordered by relevance/match quality?
   - Ordered by file modification time?
   - Left in discovery order for performance?

   Addressed in doc comments.

6. **Concurrent access**: For the workspace implementations:
   - Should MockWorkspace be thread-safe for testing concurrent scenarios?
   - Should PhysicalWorkspace handle git repository locks?
   - How should caching interact with external file system changes?

   TBD, revisit this later

7. **Error propagation**: Currently functions return Vec<FsSearchResult>, but:
   - Should parse errors in individual files be ignored or surfaced?
   - Should file system access errors abort the search or continue?
   - Should there be a separate error enum vs empty results?

   Addressed in signature updates

8. **Memory usage patterns**: For large repositories:
   - Should there be a maximum number of files to search?
   - Should file contents be streamed vs loaded entirely into arena?
   - Should results be lazily evaluated vs eagerly computed?

   TBD, revisit this later. For now keep things simple, return everything eagerly all at once

*/
