use crate::FindRsItemArenas;
use thiserror::Error;

use crate::full_sha::FullSha;
use crate::{Query, SearchResult};

pub(crate) use crate::workspace_cached::History;

/// Search for items matching a query in all Rust files at a specific git ref,
/// recursively within the given glob pattern.
///
/// Globs are matched assuming the CWD is the repo root.
///
/// Parse errors are handled by ignoring the invalid file.
///
/// Ordering of results is alphabetical by file, then in order of occurrence in the file.
pub fn fs_find_at_ref<'repo: 'request, 'request, Fsp>(
    repo_arena: &'repo FindRsItemArenas,
    repo: &'repo crate::workspace_cached::Workspace<'repo, Fsp>,
    git_ref: &str,
    glob: &glob::Pattern,
    query: &Query,
) -> Result<Vec<FsSearchResult<'repo>>, FindAtRefError>
where
    Fsp: crate::fs_provider::FsProvider<'repo>,
{
    let results = fs_find_impl(
        glob,
        query,
        || repo.tracked_files_at_ref(repo_arena, git_ref),
        |path| repo.file_contents_at_ref(repo_arena, git_ref, path),
        |path: &std::path::PathBuf| -> Result<Option<&'repo syn::Ident>, WorkspaceError> {
            Ok(repo.crate_name_at_ref(repo_arena, git_ref, path.as_path()))
        },
        |path: &std::path::PathBuf| -> Result<Option<&'repo syn::Ident>, WorkspaceError> {
            Ok(repo.module_ident_at_ref(repo_arena, git_ref, path.as_path()))
        },
        |path: &std::path::PathBuf, ident: &str| -> Option<bool> {
            repo.bloom_definitely_absent_at_ref(repo_arena, git_ref, path.as_path(), ident)
        },
    )?;

    Ok(results)
}

/// Search for items matching a query in all Rust files in the current worktree,
/// recursively within the given glob pattern.
pub fn fs_find_in_worktree<'repo: 'request, 'request, Fsp>(
    req_arena: &'request FindRsItemArenas,
    repo: &'repo crate::workspace_cached::Workspace<'repo, Fsp>,
    glob: &glob::Pattern,
    query: &Query,
) -> Result<Vec<FsSearchResult<'request>>, FindInWorktreeError>
where
    Fsp: crate::fs_provider::FsProvider<'repo>,
{
    // Create a per-request cache RefCell and thread it through to workspace methods
    let request_cache: std::cell::RefCell<Option<crate::workspace_cached::FsState<'request>>> =
        std::cell::RefCell::new(None);
    let get_files = || repo.tracked_files_in_worktree(req_arena, &request_cache);
    let get_content = |path: &'request std::path::PathBuf| {
        repo.file_contents_in_worktree(req_arena, &request_cache, path)
    };
    let get_crate = |path: &'request std::path::PathBuf| -> Result<Option<&'request syn::Ident>, WorkspaceError> {
        Ok(repo.crate_name_in_worktree(req_arena, &request_cache, path.as_path()))
    };
    let get_module = |path: &'request std::path::PathBuf| -> Result<Option<&'request syn::Ident>, WorkspaceError> {
        Ok(repo.module_ident_in_worktree(req_arena, &request_cache, path.as_path()))
    };
    let bloom = |path: &std::path::PathBuf, ident: &str| -> Option<bool> {
        repo.bloom_definitely_absent_in_worktree(req_arena, &request_cache, path.as_path(), ident)
    };
    let results = fs_find_impl(
        glob,
        query,
        get_files,
        get_content,
        get_crate,
        get_module,
        bloom,
    )?;

    Ok(results)
}

/// Generic helper function for filesystem search operations.
/// Takes closures to abstract over different file retrieval strategies.
fn fs_find_impl<'arena, GetFiles, GetContent, GetCrate, GetModule, BloomCheck>(
    glob: &glob::Pattern,
    query: &Query,
    get_files: GetFiles,
    get_content: GetContent,
    get_crate: GetCrate,
    get_module: GetModule,
    bloom_definitely_absent: BloomCheck,
) -> Result<Vec<FsSearchResult<'arena>>, WorkspaceError>
where
    GetFiles: FnOnce() -> Result<&'arena [std::path::PathBuf], WorkspaceError>,
    GetContent: Fn(&'arena std::path::PathBuf) -> Result<&'arena syn::File, WorkspaceError>,
    GetCrate: Fn(&'arena std::path::PathBuf) -> Result<Option<&'arena syn::Ident>, WorkspaceError>,
    GetModule: Fn(&'arena std::path::PathBuf) -> Result<Option<&'arena syn::Ident>, WorkspaceError>,
    BloomCheck: Fn(&std::path::PathBuf, &str) -> Option<bool>,
{
    let mut results = Vec::new();

    let tracked_files = get_files()?;

    // Do not precompute crate map here; call `get_crate` per file so the
    // workspace can update caches via interior mutability while computing idents.

    // Extract last identifier once per query
    let last_ident_opt = query
        .path_suffix
        .path
        .segments
        .last()
        .map(|s| s.ident.to_string());

    for file_path in tracked_files {
        // Check if file matches the glob pattern and is a Rust file
        if !glob.matches_path(file_path.as_path()) {
            continue;
        }
        if file_path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }

        // Get the parsed file via the content provider
        let parsed = match get_content(file_path) {
            Ok(parsed_file) => parsed_file,
            Err(_) => continue, // Skip files that can't be read
        };

        // Bloom prefilter: if we have a last ident and the Bloom says it's definitely absent,
        // skip running the visitor for this file. Unknown/maybe => proceed.
        if let Some(last_ident) = &last_ident_opt
            && let Some(true) = bloom_definitely_absent(file_path, last_ident.as_str())
        {
            #[cfg(test)]
            {
                BLOOM_SKIPPED_COUNT.with(|c| c.replace(c.get() + 1));
            }
            continue;
        }

        // Build workspace context BEFORE searching
        let mut initial_context = Vec::new();

        // Ask the workspace for the crate ident for this file. The workspace
        // may compute it by looking for a Cargo.toml in parent dirs and may
        // update its internal caches while doing so.
        // Ask the workspace for the crate ident for this file. The workspace
        // may compute it by looking for a Cargo.toml in parent dirs and may
        // update its internal caches while doing so. Allocation and caching
        // of crate idents must happen inside the workspace implementation so
        // repeated lookups don't re-allocate; therefore we do not perform any
        // fallback allocation here.
        if let Ok(Some(id)) = get_crate(file_path) {
            let crate_entry = crate::StackEntry::Crate { snake_name: id };
            initial_context.push(crate_entry);
        }

        // Add file module context if this file creates a module (None for lib.rs and mod.rs)
        if let Ok(Some(mod_ident_ref)) = get_module(file_path) {
            let file_entry = crate::StackEntry::FileModule {
                snake_name: mod_ident_ref,
            };
            initial_context.push(file_entry);
        }

        // Call workspace-provided module ident helpers via a closure passed in as part of the
        // fs_find_impl generic parameters. The get_crate closure is used for crate idents; we
        // reuse that generic mechanism for module idents by expecting the caller to provide
        // the appropriate function when invoking fs_find_impl. (See Workspace trait additions.)
        // Here we cast to the appropriate signature by calling a second closure available in
        // the outer scope (module ident provider).

        // Search within the parsed file WITH the context already set
        #[cfg(test)]
        VISITOR_RUN_COUNT.with(|c| c.replace(c.get() + 1));
        let search_results = crate::find_with_context(parsed, query, initial_context);

        if !search_results.is_empty() {
            results.push(FsSearchResult {
                file: file_path.clone(),
                results: search_results,
            });
        }
    } // end for file_path in tracked_files
    // Sort results alphabetically by file path
    results.sort_by(|a, b| a.file.cmp(&b.file));

    Ok(results)
}

#[cfg(test)]
thread_local! {
    static VISITOR_RUN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BLOOM_SKIPPED_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Comprehensive error enum for workspace operations
#[derive(Error, Debug)]
pub enum WorkspaceError {
    #[error("Git reference '{git_ref}' not found")]
    GitRefNotFound { git_ref: String },

    #[error("File '{path}' not found")]
    FileNotFound { path: std::path::PathBuf },

    #[error("File '{path}' not tracked by git")]
    FileNotTracked { path: std::path::PathBuf },

    #[error("Git operation failed: {message}")]
    GitOperationFailed { message: String },

    #[error("IO error: {source}")]
    IoError {
        #[from]
        source: std::io::Error,
    },

    #[error("UTF-8 conversion error: {source}")]
    Utf8Error {
        #[from]
        source: std::str::Utf8Error,
    },
}

#[derive(Debug, Error)]
#[error("Error finding items at git ref: {source}")]
pub struct FindAtRefError {
    #[from]
    pub source: WorkspaceError,
}

#[derive(Debug, Error)]
#[error("Error finding items in worktree: {source}")]
pub struct FindInWorktreeError {
    #[from]
    pub source: WorkspaceError,
}

/// Results from searching a single file, containing the file path and all matching items found.
// #[derive(Debug)]
pub struct FsSearchResult<'ast> {
    pub file: std::path::PathBuf,
    pub results: Vec<SearchResult<'ast>>,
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

// crate name helpers are implemented by `parse_crate_name_from_toml` and
// `crate_name_from_path_fallback` — we no longer need the older helper.

// mod_snake_case_ident_simple removed as unused — keep logic centralized in
// `module_name_from_path` instead so ident derivation and caching happen in one place.

// Helper: parse crate name from Cargo.toml content and convert kebab -> snake
pub(crate) fn parse_crate_name_from_toml(content: &str) -> Option<String> {
    toml::from_str::<toml::Table>(content).ok().and_then(|tbl| {
        tbl.get("package")
            .and_then(|pkg| pkg.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.replace('-', "_"))
    })
}

// Helper: derive crate name from a filesystem path by finding the parent of `src`
pub(crate) fn crate_name_from_path_fallback(path: &std::path::Path) -> Option<String> {
    let mut current = path;
    while let Some(parent) = current.parent() {
        if current.file_name() == Some(std::ffi::OsStr::new("src"))
            && let Some(crate_name) = parent.file_name().and_then(|s| s.to_str())
            && !crate_name.is_empty()
        {
            return Some(crate_name.replace('-', "_"));
        }
        current = parent;
    }
    None
}

// Helper: compute module name from file or directory path (returns snake-case string)
pub(crate) fn module_name_from_path(path: &std::path::Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    if file_name == "lib.rs" || file_name == "mod.rs" {
        return None;
    }
    if let Some(stem) = file_name.strip_suffix(".rs") {
        return Some(stem.replace('-', "_"));
    }
    if path.is_dir() {
        return Some(file_name.replace('-', "_"));
    }
    None
}

/// Represents either a specific git ref or the current worktree state.
pub enum MaybeGitRef<'a> {
    GitRef(&'a str),
    CurrentWorktree,
}

/// Shared helper that implements the cache-first resolution logic for git refs.
///
/// The caller supplies a `run_git` callback that performs the actual git
/// invocation (e.g., `git rev-parse`) and returns the resolved full-hex
/// string. This keeps subprocess/git-specific code outside the shared logic.
pub(crate) fn resolve_ref_common<'repo, F>(
    cache: &std::cell::RefCell<History<'repo>>,
    git_ref: &str,
    mut run_git: F,
) -> Result<FullSha, WorkspaceError>
where
    F: FnMut(&str) -> Result<String, WorkspaceError>,
{
    // If it already looks like a full SHA, validate and return it.
    if git_ref.len() == 40 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
        return <FullSha as std::str::FromStr>::from_str(git_ref)
            .map_err(|e| WorkspaceError::GitOperationFailed { message: e });
    }

    // If this looks like a hex prefix and is at least 5 hex chars long,
    // attempt a cache-only resolution using known commit SHAs to avoid calling
    // out to `git` when possible.
    if git_ref.len() >= 5 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut matches: Vec<FullSha> = Vec::new();
        for key in cache.borrow().commits.keys() {
            if let Ok(true) = key.matches_prefix_nibbles(git_ref) {
                matches.push(*key);
            }
        }
        if matches.len() == 1 {
            return Ok(matches[0]);
        }
        // If 0 or >1 matches, fall through to git to be correct.
    }

    // Delegate to provider-specific git invocation.
    let resolved = run_git(git_ref)?;
    <FullSha as std::str::FromStr>::from_str(resolved.trim())
        .map_err(|e| WorkspaceError::GitOperationFailed { message: e })
}

#[cfg(test)]
mod tests {
    use super::*;
    use expect_test::{Expect, expect};
    type MockWorkspace<'repo, 'request> =
        crate::workspace_cached::Workspace<'repo, crate::fs_providers::MockFs>;

    fn check(results: Vec<FsSearchResult>, expect: Expect) {
        // Create a lossless representation using the FsSearchResult display implementation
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

    /// Create a minimal MockWorkspace with a single Rust file in the current worktree.
    fn create_simple_workspace<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub struct MyStruct {
    pub value: i32,
}

impl MyStruct {
    pub fn new(value: i32) -> Self {
        Self { value }
    }
}
"#,
            ),
        ];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    /// Create a MockWorkspace with both current worktree and historical git ref data.
    fn create_workspace_with_history<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        // Current worktree state files
        let current_files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub struct MyStruct {
    pub value: i32,
    pub name: String,  // Added in current version
}

impl MyStruct {
    pub fn new(value: i32, name: String) -> Self {
        Self { value, name }
    }
}
"#,
            ),
        ];

        // Historical state files
        let historical_files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub struct MyStruct {
    pub value: i32,
}

impl MyStruct {
    pub fn new(value: i32) -> Self {
        Self { value }
    }
}
"#,
            ),
        ];

        let dummy_full =
            <FullSha as std::str::FromStr>::from_str("0123456789abcdef0123456789abcdef01234567")
                .map_err(|e| WorkspaceError::GitOperationFailed { message: e })
                .unwrap();
        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in &current_files {
            mock.files.insert(p.clone(), s.to_string());
        }
        // Track historical file list and contents
        let mut hist_list: Vec<std::path::PathBuf> = Vec::new();
        let mut hist_map: std::collections::HashMap<std::path::PathBuf, String> =
            std::collections::HashMap::new();
        for (p, s) in &historical_files {
            hist_list.push(p.clone());
            hist_map.insert(p.clone(), s.to_string());
        }
        mock.commits.insert(dummy_full, hist_list);
        mock.commit_contents.insert(dummy_full, hist_map);
        crate::workspace_cached::Workspace::new(mock)
    }

    /// Create a multi-file workspace with modules.
    fn create_multi_file_workspace<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub mod utils;
pub mod models;

pub use models::User;
"#,
            ),
            (
                std::path::PathBuf::from("src/utils.rs"),
                r#"
pub fn helper_function() -> String {
    "helper".to_string()
}
"#,
            ),
            (
                std::path::PathBuf::from("src/models.rs"),
                r#"
pub struct User {
    pub id: u64,
    pub name: String,
}

impl User {
    pub fn new(id: u64, name: String) -> Self {
        Self { id, name }
    }
}
"#,
            ),
        ];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    #[test]
    fn test_bloom_prefilter_skips_non_matching_files_worktree() {
        // Reset counters
        super::VISITOR_RUN_COUNT.with(|c| c.set(0));
        super::BLOOM_SKIPPED_COUNT.with(|c| c.set(0));

        // Workspace with two Rust files; only one contains the ident "User"
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/a.rs"),
                r#"
pub struct User {
    pub id: u64,
}
"#,
            ),
            (
                std::path::PathBuf::from("src/b.rs"),
                r#"
pub fn helper() -> i32 { 1 }
"#,
            ),
        ];
        let request_arena = FindRsItemArenas::new();
        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        let workspace: MockWorkspace = crate::workspace_cached::Workspace::new(mock);

        let query = crate::Query {
            path_suffix: syn::parse_str("User").unwrap(),
        };
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // One matching file, one skipped by Bloom
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].file, std::path::PathBuf::from("src/a.rs"));
        assert_eq!(results[0].results.len(), 1);
        let rendered = results[0].results[0].to_string();
        assert!(rendered.contains("struct User"));

        let visited = super::VISITOR_RUN_COUNT.with(|c| c.get());
        let skipped = super::BLOOM_SKIPPED_COUNT.with(|c| c.get());
        assert_eq!(visited, 1, "expected visitor to run only for matching file");
        assert_eq!(skipped, 1, "expected bloom to skip the non-matching file");
    }

    #[test]
    fn test_bloom_prefilter_skips_non_matching_files_at_ref() {
        // Reset counters
        super::VISITOR_RUN_COUNT.with(|c| c.set(0));
        super::BLOOM_SKIPPED_COUNT.with(|c| c.set(0));

        let _repo_arena = FindRsItemArenas::new();
        let _request_arena = FindRsItemArenas::new();

        // Prepare historical commit with two files
        let full =
            <FullSha as std::str::FromStr>::from_str("0123456789abcdef0123456789abcdef01234567")
                .map_err(|e| WorkspaceError::GitOperationFailed { message: e })
                .unwrap();

        let mut mock = crate::fs_providers::MockFs::new();
        // Worktree can be empty for this test; we search at ref
        let mut hist_list: Vec<std::path::PathBuf> = vec![
            std::path::PathBuf::from("Cargo.toml"),
            std::path::PathBuf::from("src/a.rs"),
            std::path::PathBuf::from("src/b.rs"),
        ];
        hist_list.sort();
        let mut hist_map: std::collections::HashMap<std::path::PathBuf, String> =
            std::collections::HashMap::new();
        hist_map.insert(
            std::path::PathBuf::from("Cargo.toml"),
            r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#
            .to_string(),
        );
        hist_map.insert(
            std::path::PathBuf::from("src/a.rs"),
            "pub struct Foo;".to_string(),
        );
        hist_map.insert(
            std::path::PathBuf::from("src/b.rs"),
            "pub fn helper() {}".to_string(),
        );
        mock.commits.insert(full, hist_list);
        mock.commit_contents.insert(full, hist_map);
        let workspace: MockWorkspace = crate::workspace_cached::Workspace::new(mock);

        let query = crate::Query {
            path_suffix: syn::parse_str("Foo").unwrap(),
        };
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results =
            fs_find_at_ref(&_repo_arena, &workspace, "0123456", &search_pattern, &query).unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].file, std::path::PathBuf::from("src/a.rs"));
        assert_eq!(results[0].results.len(), 1);
        let rendered = results[0].results[0].to_string();
        assert!(rendered.contains("struct Foo"));

        let visited = super::VISITOR_RUN_COUNT.with(|c| c.get());
        let skipped = super::BLOOM_SKIPPED_COUNT.with(|c| c.get());
        assert_eq!(visited, 1);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn test_fs_find_at_ref_historical() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("src/**").unwrap();
        // Use a prefix of the canonical dummy SHA used in the history map above.
        let results =
            fs_find_at_ref(&repo_arena, &workspace, "0123456", &search_pattern, &query).unwrap();

        check(
            results,
            expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_at_ref_nonexistent_git_ref() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let result = fs_find_at_ref(
            &repo_arena,
            &workspace,
            "nonexistent_ref", // This ref doesn't exist in our test data
            &search_pattern,
            &query,
        );

        // Should return an error for non-existent git ref
        assert!(result.is_err());
        if let Err(err) = result {
            match err.source {
                WorkspaceError::GitRefNotFound { git_ref } => {
                    assert_eq!(git_ref, "nonexistent_ref");
                }
                _ => panic!("Expected GitRefNotFound error"),
            }
        }
    }

    #[test]
    fn test_fs_find_glob_pattern_filtering() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("User").unwrap(),
        };

        // Test specific file pattern matching
        let specific_pattern = glob::Pattern::new("src/models.rs").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &specific_pattern, &query).unwrap();

        check(
            results,
            expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]],
        );
    }

    /// Create a workspace with no Cargo.toml file to test directory name fallback
    fn create_workspace_no_cargo_toml<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![(
            std::path::PathBuf::from("rs_mcp/src/lib.rs"),
            r#"
pub struct FallbackStruct {
    pub value: i32,
}
"#,
        )];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    /// Create a workspace with malformed Cargo.toml to test fallback
    fn create_workspace_malformed_cargo_toml<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("rs_mcp/Cargo.toml"),
                r#"[package
name = "broken-toml
version = 0.1.0"#, // Missing closing bracket and quotes
            ),
            (
                std::path::PathBuf::from("rs_mcp/src/lib.rs"),
                r#"
pub struct MalformedStruct {
    pub value: i32,
}
"#,
            ),
        ];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    /// Create a workspace with Cargo.toml missing package.name to test fallback
    fn create_workspace_no_package_name<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("rs_mcp/Cargo.toml"),
                r#"[package]
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("rs_mcp/src/lib.rs"),
                r#"
pub struct NoNameStruct {
    pub value: i32,
}
"#,
            ),
        ];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    /// Create a workspace with kebab-case package name to test conversion
    fn create_workspace_kebab_case_name<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        _request_arena: &'request FindRsItemArenas,
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "kebab-case-crate"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub struct KebabStruct {
    pub value: i32,
}
"#,
            ),
        ];

        let mut mock = crate::fs_providers::MockFs::new();
        for (p, s) in files {
            mock.files.insert(p, s.to_string());
        }
        crate::workspace_cached::Workspace::new(mock)
    }

    #[test]
    fn test_fs_find_fallback_no_cargo_toml() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_no_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::FallbackStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // Should fall back to directory name "rs_mcp" when no Cargo.toml
        check(
            results,
            expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct FallbackStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_fallback_malformed_cargo_toml() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_malformed_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::MalformedStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // Should fall back to directory name "rs_mcp" when Cargo.toml is malformed
        check(
            results,
            expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct MalformedStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_fallback_no_package_name() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_no_package_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::NoNameStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // Should fall back to directory name "rs_mcp" when package.name is missing
        check(
            results,
            expect![[r#"
            Found 1 items:
            rs_mcp/src/lib.rs:
              crate rs_mcp @ [1:0, 1:0) -> struct NoNameStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_kebab_case_conversion() {
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_kebab_case_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("KebabStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // Should convert kebab-case to snake_case
        check(
            results,
            expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate kebab_case_crate @ [1:0, 1:0) -> struct KebabStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_with_crate_prefix() {
        // This test demonstrates that searching for a crate-prefixed path works correctly
        // now that the crate context is injected BEFORE the search, not after
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_simple_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::MyStruct").unwrap(),
        };

        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // This now correctly finds the struct when searching with crate prefix
        check(
            results,
            expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]],
        );
    }

    #[test]
    fn test_fs_find_with_module_prefix() {
        // This test demonstrates that searching for a module-prefixed path works correctly
        // now that the module context is injected BEFORE the search, not after
        let repo_arena = FindRsItemArenas::new();
        let request_arena = FindRsItemArenas::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::models::User").unwrap(),
        };

        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results =
            fs_find_in_worktree(&request_arena, &workspace, &search_pattern, &query).unwrap();

        // This now correctly finds the struct when searching with full crate+module prefix
        check(
            results,
            expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]],
        );
    }
}
