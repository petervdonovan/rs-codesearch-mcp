use std::collections::HashMap;
use std::cell::RefCell;

use crate::FindRsItemArenas;
use thiserror::Error;

use crate::{Query, SearchResult};
use crate::full_sha::FullSha;
use bloomfilter::Bloom;
// no extra imports

/// Search for items matching a query in all Rust files at a specific git ref, 
/// recursively within the given glob pattern.
/// 
/// Globs are matched assuming the CWD is the repo root.
/// 
/// Parse errors are handled by ignoring the invalid file.
/// 
/// Ordering of results is alphabetical by file, then in order of occurrence in the file.
pub fn fs_find_at_ref<'repo: 'request, 'request>(repo_arena: &'repo FindRsItemArenas, repo: &impl Workspace<'repo, 'request>, git_ref: &str, glob: &glob::Pattern, query: &Query) -> Result<Vec<FsSearchResult<'repo>>, FindAtRefError> {
    let results = fs_find_impl(
        repo_arena,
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
    )?;

    Ok(results)
}

/// Search for items matching a query in all Rust files in the current worktree,
/// recursively within the given glob pattern.
pub fn fs_find_in_worktree<'repo: 'request, 'request>(req_arena: &'request FindRsItemArenas, repo: &impl Workspace<'repo, 'request>, glob: &glob::Pattern, query: &Query) -> Result<Vec<FsSearchResult<'request>>, FindInWorktreeError> {
    let results = fs_find_impl(
        req_arena,
        glob,
        query,
        || repo.tracked_files_in_worktree(req_arena),
        |path| repo.file_contents_in_worktree(req_arena, path),
        |path: &std::path::PathBuf| -> Result<Option<&'request syn::Ident>, WorkspaceError> {
            Ok(repo.crate_name_in_worktree(req_arena, path.as_path()))
        },
        |path: &std::path::PathBuf| -> Result<Option<&'request syn::Ident>, WorkspaceError> {
            Ok(repo.module_ident_in_worktree(req_arena, path.as_path()))
        },
    )?;

    Ok(results)
}

/// Generic helper function for filesystem search operations.
/// Takes closures to abstract over different file retrieval strategies.
fn fs_find_impl<'arena, GetFiles, GetContent, GetCrate, GetModule>(
    _arena: &'arena FindRsItemArenas,
    glob: &glob::Pattern,
    query: &Query,
    get_files: GetFiles,
    get_content: GetContent,
    get_crate: GetCrate,
    get_module: GetModule,
) -> Result<Vec<FsSearchResult<'arena>>, WorkspaceError>
where
    GetFiles: FnOnce() -> Result<&'arena [std::path::PathBuf], WorkspaceError>,
    GetContent: Fn(&'arena std::path::PathBuf) -> Result<&'arena syn::File, WorkspaceError>,
    GetCrate: Fn(&'arena std::path::PathBuf) -> Result<Option<&'arena syn::Ident>, WorkspaceError>,
    GetModule: Fn(&'arena std::path::PathBuf) -> Result<Option<&'arena syn::Ident>, WorkspaceError>,
{
    let mut results = Vec::new();
    
    let tracked_files = get_files()?;
    
    // Precompute crate directory -> ident map by scanning tracked files for Cargo.toml
    // Don't precompute crate map here; call `get_crate` per file so the
    // workspace implementation can update caches via interior mutability,
    // just like `get_content` does. This keeps the semantics consistent and
    // avoids subtle key-mismatch issues between different path representations.
    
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
                let file_entry = crate::StackEntry::FileModule { snake_name: mod_ident_ref };
                initial_context.push(file_entry);
            }
            
            // Call workspace-provided module ident helpers via a closure passed in as part of the
            // fs_find_impl generic parameters. The get_crate closure is used for crate idents; we
            // reuse that generic mechanism for module idents by expecting the caller to provide
            // the appropriate function when invoking fs_find_impl. (See Workspace trait additions.)
            // Here we cast to the appropriate signature by calling a second closure available in
            // the outer scope (module ident provider).
            
            // Search within the parsed file WITH the context already set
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
        source: std::io::Error 
    },
    
    #[error("UTF-8 conversion error: {source}")]
    Utf8Error {
        #[from]
        source: std::str::Utf8Error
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

/// Simple crate name discovery that checks for Cargo.toml or falls back to directory name
fn crate_snake_case_ident<'a>(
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
                if let Ok(parsed_toml) = toml::from_str::<toml::Table>(cargo_toml_content)
                    && let Some(package) = parsed_toml.get("package")
                        && let Some(name) = package.get("name")
                            && let Some(crate_name) = name.as_str() {
                                let ident_name = crate_name.replace("-", "_");
                                return Some(syn::Ident::new(&ident_name, proc_macro2::Span::call_site()));
                            }
            }
            
            // Fallback to directory name if Cargo.toml parsing fails
            if let Some(crate_name) = parent.file_name().and_then(|s| s.to_str())
                && !crate_name.is_empty() {
                    let ident_name = crate_name.replace("-", "_");
                    return Some(syn::Ident::new(&ident_name, proc_macro2::Span::call_site()));
                }
        }
        current = parent;
    }
    
    None
}

/// Simple version that doesn't require workspace parameter
#[allow(dead_code)]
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
    if let Some(stem) = file_name.strip_suffix(".rs") {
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

// Helper: parse crate name from Cargo.toml content and convert kebab -> snake
pub(crate) fn parse_crate_name_from_toml(content: &str) -> Option<String> {
    toml::from_str::<toml::Table>(content).ok()
        .and_then(|tbl| tbl.get("package")
            .and_then(|pkg| pkg.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.replace('-', "_")))
}

// Helper: derive crate name from a filesystem path by finding the parent of `src`
pub(crate) fn crate_name_from_path_fallback(path: &std::path::Path) -> Option<String> {
    let mut current = path;
    while let Some(parent) = current.parent() {
        if current.file_name() == Some(std::ffi::OsStr::new("src")) {
            if let Some(crate_name) = parent.file_name().and_then(|s| s.to_str()) {
                if !crate_name.is_empty() {
                    return Some(crate_name.replace('-', "_"));
                }
            }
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

/// Abstraction over filesystem access, supporting both historical git refs and current worktree.
/// Uses arena allocation for efficient memory management of file contents.
pub trait Workspace<'repo: 'request, 'request> {
    /// Get list of tracked files at a specific git ref, allocated in the repo arena.]
    /// 
    /// Files are given relative to the repo root.
    fn tracked_files_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<&'repo [std::path::PathBuf], WorkspaceError>;
    /// Get file contents at a specific git ref, allocated in the repo arena.
    fn file_contents_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Result<&'repo syn::File, WorkspaceError>;
    /// Get list of tracked files in current worktree, allocated in the request arena.
    /// 
    /// Files are given relative to the repo root.
    fn tracked_files_in_worktree(&self, arena: &'request FindRsItemArenas) -> Result<&'request [std::path::PathBuf], WorkspaceError>;
    /// Get file contents in current worktree, allocated in the request arena.
    fn file_contents_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Result<&'request syn::File, WorkspaceError>;
    /// Optionally provide a crate identifier (from Cargo.toml) for the directory containing `path`.
    // Return an arena-allocated `syn::Ident` reference when available to avoid
    // allocating on every lookup. Implementations that need to compute and
    // cache the ident should allocate it into the provided arena only when
    // inserting into their cache; otherwise return a reference to an existing
    // cached ident.
    fn crate_name_at_ref(&self, _arena: &'repo FindRsItemArenas, _git_ref: &str, _path: &'repo std::path::Path) -> Option<&'repo syn::Ident> { None }
    fn crate_name_in_worktree(&self, _arena: &'request FindRsItemArenas, _path: &'request std::path::Path) -> Option<&'request syn::Ident> { None }

    /// Optionally provide a module identifier (from file or directory name) for `path`.
    /// Implementations that need to compute and cache the ident should allocate it
    /// into the provided arena only when inserting into their cache; otherwise
    /// return a reference to an existing cached ident.
    fn module_ident_at_ref(&self, _arena: &'repo FindRsItemArenas, _git_ref: &str, _path: &'repo std::path::Path) -> Option<&'repo syn::Ident> { None }
    fn module_ident_in_worktree(&self, _arena: &'request FindRsItemArenas, _path: &'request std::path::Path) -> Option<&'request syn::Ident> { None }

    /// Resolve an arbitrary git ref (branch name, HEAD, or SHA prefix) into a
    /// canonical full SHA. Implementations that can call out to `git` should
    /// perform the resolution there; in-memory/mock implementations may resolve
    /// prefixes against their cached keys.
    fn resolve_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<FullSha, WorkspaceError>;
}

/// Represents either a specific git ref or the current worktree state.
pub enum MaybeGitRef<'a> {
    GitRef(&'a str),
    CurrentWorktree,
}

// FullSha is provided by `crate::full_sha` and represents a fixed-size 20-byte SHA.

/// Cache of historical filesystem states, keyed by canonical full git SHAs.
#[derive(Default)]
pub(crate) struct History<'a> {
    pub(crate) commits: HashMap<FullSha, FsState<'a>>,
}

/// Shared helper that implements the cache-first resolution logic for git refs.
///
/// The caller supplies a `run_git` callback that performs the actual git
/// invocation (e.g., `git rev-parse`) and returns the resolved full-hex
/// string. This keeps subprocess/git-specific code outside the shared logic.
pub(crate) fn resolve_ref_common<'repo, F>(
    cache: &RefCell<History<'repo>>,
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

/// Snapshot of filesystem state with cached file contents.
#[derive(Default)]
pub(crate) struct FsState<'a> {
    file_names_sorted: &'a [std::path::PathBuf],
    /// Parsed syn::File objects allocated in an arena and referenced here
    parsed_files: HashMap<&'a std::path::Path, &'a syn::File>,
    /// Per-file Bloom filters of identifier bytes (owned by FsState)
    token_blooms: HashMap<&'a std::path::Path, Bloom<Vec<u8>>>,
    // Optional crate name mapping for directories (extracted from Cargo.toml where available)
    // Keyed by PathBuf (directory containing the Cargo.toml) to avoid string formatting
    /// Optional module name cache keyed by file path or directory path
    module_names: HashMap<std::path::PathBuf, &'a syn::Ident>,

    // mismatches between insertion and lookup.
    crate_names: HashMap<std::path::PathBuf, &'a syn::Ident>,
}

/// In-memory workspace implementation with separated current state and historical cache.
#[derive(Default)]
pub(crate) struct InMemoryWorkspace<'repo, 'request> {
    pub(crate) current_state: RefCell<Option<FsState<'request>>>,
    pub(crate) cached_files: RefCell<History<'repo>>,
}

impl<'a> FsState<'a> {
    #[cfg(test)]
    fn from_files_eager(arena: &'a FindRsItemArenas, files: &[(std::path::PathBuf, &str)]) -> Self {
        let mut vec_owned: Vec<std::path::PathBuf> = Vec::new();
    let mut parsed_files: HashMap<&'a std::path::Path, &'a syn::File> = HashMap::new();
    let mut token_blooms: HashMap<&'a std::path::Path, Bloom<Vec<u8>>> = HashMap::new();
    let mut crate_names: HashMap<std::path::PathBuf, &'a syn::Ident> = HashMap::new();

    for (path, content) in files {
            // allocate a PathBuf in arena
            let arena_path = arena.path_buf.alloc(path.clone());
            vec_owned.push(arena_path.clone());

                // If this file is a Cargo.toml, try to extract package.name
                if arena_path.file_name().and_then(|s| s.to_str()) == Some("Cargo.toml") {
                    if let Some(name) = crate_name_from_path_fallback(arena_path.as_path()).or_else(|| parse_crate_name_from_toml(content)) {
                        let ident_name = name;
                        let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                        let allocated_ident = arena.syn_ident.alloc(ident);
                        // key by directory containing Cargo.toml (use root path "" when none)
                        let crate_dir: std::path::PathBuf = arena_path.parent().map(|p| p.to_path_buf()).unwrap_or(std::path::PathBuf::from(""));
                        eprintln!("[debug] from_files_eager insert crate key='{}' for file={}", crate_dir.display(), arena_path.display());
                        crate_names.insert(crate_dir, allocated_ident);
                    }
                }

                // parse the file and allocate in arena (if it's Rust)
                if let Ok(parsed) = syn::parse_file(content) {
                    let allocated = arena.syn_file.alloc(parsed);
                    let allocated_ref: &'a syn::File = &*allocated;
                    parsed_files.insert(arena_path.as_path(), allocated_ref);

                    // Build a small bloom filter of identifiers from the parsed file
                    let mut bloom = Bloom::new_for_fp_rate(64, 0.01);
                    // Walk the AST and collect idents
                    struct IdentCollector<'b> {
                        bloom: &'b mut Bloom<Vec<u8>>,
                    }
                    impl<'b> syn::visit::Visit<'_> for IdentCollector<'b> {
                        fn visit_ident(&mut self, ident: &syn::Ident) {
                            let bytes = ident.to_string().into_bytes();
                            self.bloom.set(&bytes);
                        }
                    }

                    let mut collector = IdentCollector { bloom: &mut bloom };
                    syn::visit::visit_file(&mut collector, allocated_ref);
                    token_blooms.insert(arena_path.as_path(), bloom);
                }
            }

        // sort the vector
        vec_owned.sort();

        // move vector into arena
        let arena_vec = arena.path_vec.alloc(vec_owned);
        let file_names_sorted: &'a [std::path::PathBuf] = arena_vec.as_slice();

    Self { file_names_sorted, parsed_files, token_blooms, crate_names, module_names: HashMap::new() }
    }

    pub fn from_files_lazy(arena: &'a FindRsItemArenas, files: &[std::path::PathBuf]) -> Self {
        let mut vec_owned: Vec<std::path::PathBuf> = Vec::new();
    let parsed_files: HashMap<&'a std::path::Path, &'a syn::File> = HashMap::new();
    let token_blooms: HashMap<&'a std::path::Path, Bloom<Vec<u8>>> = HashMap::new();
    let crate_names: HashMap<std::path::PathBuf, &'a syn::Ident> = HashMap::new();

        for path in files {
            let arena_path = arena.path_buf.alloc(path.clone());
            vec_owned.push(arena_path.clone());
        }

        vec_owned.sort();
        let arena_vec = arena.path_vec.alloc(vec_owned);
        let file_names_sorted: &'a [std::path::PathBuf] = arena_vec.as_slice();

    Self { file_names_sorted, parsed_files, token_blooms, crate_names, module_names: HashMap::new() }
    }

    pub fn file_names_sorted(&self) -> &'a [std::path::PathBuf] {
        self.file_names_sorted
    }

    pub fn get_parsed_file(&self, path: &std::path::Path) -> Option<&'a syn::File> {
        self.parsed_files.get(path).copied()
    }

    pub fn put_parsed_file(&mut self, path: &'a std::path::Path, file: &'a syn::File) {
        self.parsed_files.insert(path, file);
    }

    pub fn put_token_bloom(&mut self, path: &'a std::path::Path, bloom: Bloom<Vec<u8>>) {
        self.token_blooms.insert(path, bloom);
    }

    pub fn get_crate_ident(&self, path: &std::path::Path) -> Option<&'a syn::Ident> {
        // Walk upwards from the file path to find a crate mapping (Cargo.toml parent)
        let mut current_opt: Option<&std::path::Path> = Some(path);
        while let Some(current) = current_opt {
            let key = current.to_path_buf();
            if let Some(id) = self.crate_names.get(&key) {
                return Some(*id);
            }
            current_opt = current.parent();
        }
        // final fallback: check root mapping (keyed by empty PathBuf)
        let root = std::path::PathBuf::from("");
        if let Some(id) = self.crate_names.get(&root) {
            return Some(*id);
        }
        None
    }

    pub fn put_crate_ident(&mut self, path: &std::path::Path, ident: &'a syn::Ident) {
        self.crate_names.insert(path.to_path_buf(), ident);
    }

    pub fn get_module_ident(&self, path: &std::path::Path) -> Option<&'a syn::Ident> {
        // Direct lookup first
        if let Some(id) = self.module_names.get(path) {
            return Some(*id);
        }
        // Walk up to parent directories if necessary
        let mut current_opt: Option<&std::path::Path> = Some(path);
        while let Some(current) = current_opt {
            let key = current.to_path_buf();
            if let Some(id) = self.module_names.get(&key) {
                return Some(*id);
            }
            current_opt = current.parent();
        }
        None
    }

    pub fn put_module_ident(&mut self, path: &std::path::Path, ident: &'a syn::Ident) {
        self.module_names.insert(path.to_path_buf(), ident);
    }

    #[allow(dead_code)]
    pub fn file_has_identifier(&self, path: &std::path::Path, ident: &str) -> Option<bool> {
        if let Some(bloom) = self.token_blooms.get(path) {
            let bytes = ident.as_bytes().to_vec();
            return Some(bloom.check(&bytes));
        }
        None
    }

    // raw text accessors removed; prefer parsed AST access
}


/// Mock workspace for testing, wrapping an in-memory implementation.
#[cfg(test)]
struct MockWorkspace<'repo, 'request>(InMemoryWorkspace<'repo, 'request>);

#[cfg(test)]
impl<'repo: 'request, 'request> Workspace<'repo, 'request> for MockWorkspace<'repo, 'request> {
    fn tracked_files_at_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<&'repo [std::path::PathBuf], WorkspaceError> {
        // Resolve the ref to a full SHA and look it up in the history cache.
        let full = self.resolve_ref(_arena, git_ref)?;
        let cached = self.0.cached_files.borrow();
        if let Some(state) = cached.commits.get(&full) {
            Ok(state.file_names_sorted)
        } else {
            Err(WorkspaceError::GitRefNotFound { git_ref: git_ref.to_string() })
        }
    }

    fn file_contents_at_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str, path: &std::path::Path) -> Result<&'repo syn::File, WorkspaceError> {
        let full = self.resolve_ref(_arena, git_ref)?;
        let cached = self.0.cached_files.borrow();
        if let Some(state) = cached.commits.get(&full) {
            if let Some(parsed) = state.get_parsed_file(path) {
                Ok(parsed)
            } else {
                Err(WorkspaceError::FileNotFound { path: path.to_path_buf() })
            }
        } else {
            Err(WorkspaceError::GitRefNotFound { git_ref: git_ref.to_string() })
        }
    }

    fn tracked_files_in_worktree(&self, _arena: &'request FindRsItemArenas) -> Result<&'request [std::path::PathBuf], WorkspaceError> {
        if let Some(state) = &*self.0.current_state.borrow() {
            Ok(state.file_names_sorted)
        } else {
            Err(WorkspaceError::FileNotFound { path: "worktree".into() })
        }
    }

    fn file_contents_in_worktree(&self, _arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Result<&'request syn::File, WorkspaceError> {
        if let Some(state) = &*self.0.current_state.borrow() {
            if let Some(parsed) = state.get_parsed_file(path) {
                Ok(parsed)
            } else {
                Err(WorkspaceError::FileNotFound { path: path.to_path_buf() })
            }
        } else {
            Err(WorkspaceError::FileNotFound { path: "worktree".into() })
        }
    }


    fn resolve_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<FullSha, WorkspaceError> {
        // Delegate to shared resolver using our cached history and a no-op git runner
        crate::fs::resolve_ref_common(&self.0.cached_files, git_ref, |_r| {
            // Mock workspace cannot run git; if not resolved from cache, return error
            Err(WorkspaceError::GitRefNotFound { git_ref: git_ref.to_string() })
        })
    }

    fn crate_name_at_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Option<&'repo syn::Ident> {
        let full = self.resolve_ref(_arena, git_ref).ok()?;
        // First check existing mappings (immutable borrow)
        {
            let cached = self.0.cached_files.borrow();
            let state = cached.commits.get(&full)?;
            if let Some(id) = state.get_crate_ident(path) {
                eprintln!("[debug] crate_name_at_ref path={} -> {}", path.display(), id);
                return Some(id);
            }
            if let Some(id) = state.crate_names.values().next().copied() {
                eprintln!("[debug] crate_name_at_ref fallback path={} -> {}", path.display(), id);
                return Some(id);
            }
        }

        // Otherwise compute fallback crate name (directory-based) and cache it into FsState
        if let Some(ident) = crate_snake_case_ident(path, &|_p: &std::path::Path| { None }) {
            let allocated = _arena.syn_ident.alloc(ident);
            let crate_dir_key = path.parent().and_then(|p| if p.file_name() == Some(std::ffi::OsStr::new("src")) { p.parent().map(|pp| pp.to_path_buf()) } else { None }).unwrap_or(std::path::PathBuf::from(""));
            let mut cached_mut = self.0.cached_files.borrow_mut();
            if let Some(state_mut) = cached_mut.commits.get_mut(&full) {
                state_mut.put_crate_ident(crate_dir_key.as_path(), allocated);
            }
            eprintln!("[debug] crate_name_at_ref computed+cached path={} -> {}", path.display(), allocated);
            return Some(allocated);
        }

        eprintln!("[debug] crate_name_at_ref path={} -> None", path.display());
        None
    }

    fn crate_name_in_worktree(&self, _arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Option<&'request syn::Ident> {
        if let Some(state) = &*self.0.current_state.borrow() {
            if let Some(id) = state.get_crate_ident(path) {
                eprintln!("[debug] crate_name_in_worktree path={} -> {}", path.display(), id);
                return Some(id);
            }
            if let Some(id) = state.crate_names.values().next().copied() {
                eprintln!("[debug] crate_name_in_worktree fallback path={} -> {}", path.display(), id);
                return Some(id);
            }
        } else {
            return None;
        }

        // Compute fallback crate ident from directory name and cache it
        if let Some(ident) = crate_snake_case_ident(path, &|_p: &std::path::Path| { None }) {
            let allocated = _arena.syn_ident.alloc(ident);
            let crate_dir = path.parent().map(|p| p.to_path_buf()).unwrap_or(std::path::PathBuf::from(""));
            if let Some(state_mut) = self.0.current_state.borrow_mut().as_mut() {
                state_mut.put_crate_ident(crate_dir.as_path(), allocated);
            }
            eprintln!("[debug] crate_name_in_worktree computed+cached path={} -> {}", path.display(), allocated);
            return Some(allocated);
        }

        eprintln!("[debug] crate_name_in_worktree path={} -> None", path.display());
        None
    }

    fn module_ident_at_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Option<&'repo syn::Ident> {
        let full = self.resolve_ref(_arena, git_ref).ok()?;
        {
            let cached = self.0.cached_files.borrow();
            let state = cached.commits.get(&full)?;
            if let Some(id) = state.get_module_ident(path) {
                eprintln!("[debug] module_ident_at_ref path={} -> {}", path.display(), id);
                return Some(id);
            }
        }

        // compute fallback from filename or directory
        if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
            if fname != "lib.rs" && fname != "mod.rs" {
                if let Some(stem) = fname.strip_suffix(".rs") {
                    let ident_name = stem.replace("-", "_");
                    let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                    let allocated = _arena.syn_ident.alloc(ident);
                    let mut cached_mut = self.0.cached_files.borrow_mut();
                    if let Some(state_mut) = cached_mut.commits.get_mut(&full) {
                        state_mut.put_module_ident(path, allocated);
                    }
                    eprintln!("[debug] module_ident_at_ref computed+cached path={} -> {}", path.display(), allocated);
                    return Some(allocated);
                }
            }
        }

        if path.is_dir() {
            if let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) {
                let ident_name = dir_name.replace("-", "_");
                let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                let allocated = _arena.syn_ident.alloc(ident);
                let mut cached_mut = self.0.cached_files.borrow_mut();
                if let Some(state_mut) = cached_mut.commits.get_mut(&full) {
                    state_mut.put_module_ident(path, allocated);
                }
                eprintln!("[debug] module_ident_at_ref computed+cached dir path={} -> {}", path.display(), allocated);
                return Some(allocated);
            }
        }

        eprintln!("[debug] module_ident_at_ref path={} -> None", path.display());
        None
    }

    fn module_ident_in_worktree(&self, _arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Option<&'request syn::Ident> {
        if let Some(state) = &*self.0.current_state.borrow() {
            if let Some(id) = state.get_module_ident(path) {
                eprintln!("[debug] module_ident_in_worktree path={} -> {}", path.display(), id);
                return Some(id);
            }
        } else {
            return None;
        }

        // compute fallback and cache
        if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
            if fname != "lib.rs" && fname != "mod.rs" {
                if let Some(stem) = fname.strip_suffix(".rs") {
                    let ident_name = stem.replace("-", "_");
                    let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                    let allocated = _arena.syn_ident.alloc(ident);
                    if let Some(state_mut) = self.0.current_state.borrow_mut().as_mut() {
                        state_mut.put_module_ident(path, allocated);
                    }
                    eprintln!("[debug] module_ident_in_worktree computed+cached path={} -> {}", path.display(), allocated);
                    return Some(allocated);
                }
            }
        }

        if path.is_dir() {
            if let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) {
                let ident_name = dir_name.replace("-", "_");
                let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                let allocated = _arena.syn_ident.alloc(ident);
                if let Some(state_mut) = self.0.current_state.borrow_mut().as_mut() {
                    state_mut.put_module_ident(path, allocated);
                }
                eprintln!("[debug] module_ident_in_worktree computed+cached dir path={} -> {}", path.display(), allocated);
                return Some(allocated);
            }
        }

        eprintln!("[debug] module_ident_in_worktree path={} -> None", path.display());
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        _repo_arena: &'repo FindRsItemArenas, 
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#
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
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    /// Create a MockWorkspace with both current worktree and historical git ref data.
    fn create_workspace_with_history<'repo, 'request>(
        repo_arena: &'repo FindRsItemArenas,
        request_arena: &'request FindRsItemArenas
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
"#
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
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &current_files);

        // Historical state files
        let historical_files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#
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
"#
            )
        ];

        let old_state = FsState::from_files_eager(repo_arena, &historical_files);

        let mut history = History::default();
        // Use a dummy but valid 40-char hex string for the canonical SHA key in tests.
        let dummy_full = <FullSha as std::str::FromStr>::from_str("0123456789abcdef0123456789abcdef01234567")
            .map_err(|e| WorkspaceError::GitOperationFailed { message: e }).unwrap();
        history.commits.insert(dummy_full, old_state);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(history),
        })
    }

    /// Create a multi-file workspace with modules.
    fn create_multi_file_workspace<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas,
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "find-rs-item"
version = "0.1.0"
edition = "2021"

[dependencies]
"#
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub mod utils;
pub mod models;

pub use models::User;
"#
            ),
            (
                std::path::PathBuf::from("src/utils.rs"),
                r#"
pub fn helper_function() -> String {
    "helper".to_string()
}
"#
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
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    #[test]
    fn test_fs_find_at_ref_historical() {
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        // Use a prefix of the canonical dummy SHA used in the history map above.
        let results = fs_find_at_ref(
            &repo_arena,
            &workspace,
            "0123456",
            &search_pattern,
            &query
        ).unwrap();
        
        check(results, expect![[r#"
            Found 1 items:
            src/lib.rs:
              crate find_rs_item @ [1:0, 1:0) -> struct MyStruct @ [2:0, 4:1)"#]]);
    }

    #[test]
    fn test_fs_find_at_ref_nonexistent_git_ref() {
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_with_history(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let result = fs_find_at_ref(
            &repo_arena,
            &workspace,
            "nonexistent_ref", // This ref doesn't exist in our test data
            &search_pattern,
            &query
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
            path_suffix: syn::parse_str("User").unwrap()
        };
        
        // Test specific file pattern matching
        let specific_pattern = glob::Pattern::new("src/models.rs").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
        _repo_arena: &'repo FindRsItemArenas, 
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("rs_mcp/src/lib.rs"),
                r#"
pub struct FallbackStruct {
    pub value: i32,
}
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    /// Create a workspace with malformed Cargo.toml to test fallback
    fn create_workspace_malformed_cargo_toml<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas, 
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("rs_mcp/Cargo.toml"),
                r#"[package
name = "broken-toml
version = 0.1.0"# // Missing closing bracket and quotes
            ),
            (
                std::path::PathBuf::from("rs_mcp/src/lib.rs"),
                r#"
pub struct MalformedStruct {
    pub value: i32,
}
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    /// Create a workspace with Cargo.toml missing package.name to test fallback
    fn create_workspace_no_package_name<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas, 
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("rs_mcp/Cargo.toml"),
                r#"[package]
version = "0.1.0"
edition = "2021"

[dependencies]
"#
            ),
            (
                std::path::PathBuf::from("rs_mcp/src/lib.rs"),
                r#"
pub struct NoNameStruct {
    pub value: i32,
}
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    /// Create a workspace with kebab-case package name to test conversion
    fn create_workspace_kebab_case_name<'repo, 'request>(
        _repo_arena: &'repo FindRsItemArenas, 
        request_arena: &'request FindRsItemArenas
    ) -> MockWorkspace<'repo, 'request> {
        let files = vec![
            (
                std::path::PathBuf::from("Cargo.toml"),
                r#"[package]
name = "kebab-case-crate"
version = "0.1.0"
edition = "2021"

[dependencies]
"#
            ),
            (
                std::path::PathBuf::from("src/lib.rs"),
                r#"
pub struct KebabStruct {
    pub value: i32,
}
"#
            )
        ];

        let current_state = FsState::from_files_eager(request_arena, &files);

        MockWorkspace(InMemoryWorkspace {
            current_state: RefCell::new(Some(current_state)),
            cached_files: RefCell::new(History::default()),
        })
    }

    #[test]
    fn test_fs_find_fallback_no_cargo_toml() {
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_no_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::FallbackStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
    fn test_fs_find_fallback_malformed_cargo_toml() {
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_malformed_cargo_toml(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::MalformedStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_no_package_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("rs_mcp::NoNameStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("rs_mcp/src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_workspace_kebab_case_name(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("KebabStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_simple_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::MyStruct").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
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
    let repo_arena = FindRsItemArenas::new();
    let request_arena = FindRsItemArenas::new();
        let workspace = create_multi_file_workspace(&repo_arena, &request_arena);
        let query = crate::Query {
            path_suffix: syn::parse_str("find_rs_item::models::User").unwrap()
        };
        
        let search_pattern = glob::Pattern::new("src/**").unwrap();
        let results = fs_find_in_worktree(
            &request_arena,
            &workspace,
            &search_pattern,
            &query
        ).unwrap();
        
        // This now correctly finds the struct when searching with full crate+module prefix
        check(results, expect![[r#"
            Found 1 items:
            src/models.rs:
              crate find_rs_item @ [1:0, 1:0) -> mod models @ [1:0, 1:0) -> struct User @ [2:0, 5:1)"#]]);
    }

}
