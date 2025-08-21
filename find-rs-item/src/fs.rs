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
    let mut results = Vec::new();
    
    let tracked_files = repo.tracked_files_at_ref(repo_arena, git_ref);
    
    for file_path in tracked_files {
        // Check if file matches the glob pattern and is a Rust file
        if !glob.matches_path(file_path) {
            continue;
        }
        if !file_path.extension().map_or(false, |ext| ext == "rs") {
            continue;
        }
        
        // Get the specific file content using the path
        let file_content = repo.file_contents_at_ref(repo_arena, git_ref, file_path);
        
        // Parse the specific file content
        if let Ok(parsed_file) = syn::parse_file(file_content) {
            // Allocate the parsed file in the arena
            let parsed = repo_arena.alloc(parsed_file);
            
            // Search within the parsed file
            let search_results = crate::find(parsed, query);
            
            if !search_results.is_empty() {
                results.push(FsSearchResult {
                    file: file_path.clone(),
                    results: search_results,
                });
            }
        }
    }
    
    // Sort results alphabetically by file path
    results.sort_by(|a, b| a.file.cmp(&b.file));
    
    Ok(results)
}

/// Search for items matching a query in all Rust files in the current worktree,
/// recursively within the given glob pattern.
pub fn fs_find_in_worktree<'repo: 'request, 'request>(req_arena: &'request Bump, repo: impl Workspace<'repo, 'request>, glob: &glob::Pattern, query: &Query) -> Result<Vec<FsSearchResult<'request>>, FindInWorktreeError> {
    let mut results = Vec::new();
    
    let tracked_files = repo.tracked_files_in_worktree(req_arena);
    
    for file_path in tracked_files {
        // Check if file matches the glob pattern and is a Rust file
        if !glob.matches_path(file_path) {
            continue;
        }
        if !file_path.extension().map_or(false, |ext| ext == "rs") {
            continue;
        }
        
        // Get the specific file content using the path
        let file_content = repo.file_contents_in_worktree(req_arena, file_path);
        
        // Parse the specific file content
        if let Ok(parsed_file) = syn::parse_file(file_content) {
            // Allocate the parsed file in the arena
            let parsed = req_arena.alloc(parsed_file);
            
            // Search within the parsed file
            let search_results = crate::find(parsed, query);
            
            if !search_results.is_empty() {
                results.push(FsSearchResult {
                    file: file_path.clone(),
                    results: search_results,
                });
            }
        }
    }
    
    // Sort results alphabetically by file path
    results.sort_by(|a, b| a.file.cmp(&b.file));
    
    Ok(results)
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
pub fn crate_snake_case_ident<'repo: 'request, 'request>(_repo: impl Workspace<'repo, 'request>, _file_or_directory: &std::path::Path, _git_ref: MaybeGitRef<'request>) -> Option<syn::Ident> {
    todo!()
}

/// Determine the snake_case module name identifier for a given file or directory,
/// based on file/directory naming conventions.
pub fn mod_snake_case_ident<'repo: 'request, 'request>(_repo: impl Workspace<'repo, 'request>, _file_or_directory: &std::path::Path, _git_ref: MaybeGitRef<'request>) -> Option<syn::Ident> {
    todo!()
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
            arena.alloc_slice_fill_iter(paths.into_iter())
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
        arena.alloc_slice_fill_iter(paths.into_iter())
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
              struct MyStruct @ [2:0, 4:1)"#]]);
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
              struct MyStruct @ [2:0, 4:1)"#]]);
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
              struct User @ [2:0, 5:1)"#]]);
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
              struct User @ [2:0, 5:1)"#]]);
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
