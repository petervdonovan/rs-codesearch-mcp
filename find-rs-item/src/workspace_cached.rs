use std::path::PathBuf;
use std::collections::HashMap;

use crate::arenas::FindRsItemArenas;
use crate::fs_provider::FsProvider;
use crate::full_sha::FullSha;
use crate::fs::WorkspaceError;
use bloomfilter::Bloom;
// no Rc needed; Workspace isn't cloned

/// Cache of historical filesystem states, keyed by canonical full git SHAs.
#[derive(Default)]
pub(crate) struct History<'a> {
    pub(crate) commits: HashMap<FullSha, FsState<'a>>,
}

/// Snapshot of filesystem state with cached file contents.
#[derive(Default)]
pub(crate) struct FsState<'a> {
    file_names_sorted: &'a [std::path::PathBuf],
    /// Parsed syn::File objects allocated in an arena and referenced here
    parsed_files: HashMap<&'a std::path::Path, &'a syn::File>,
    /// Per-file Bloom filters of identifier bytes (owned by FsState)
    token_blooms: HashMap<&'a std::path::Path, Bloom<Vec<u8>>>,
    /// Optional module name cache keyed by file path or directory path
    module_names: HashMap<std::path::PathBuf, &'a syn::Ident>,
    /// Optional crate name mapping for directories (extracted from Cargo.toml where available)
    crate_names: HashMap<std::path::PathBuf, &'a syn::Ident>,
}

impl<'a> FsState<'a> {
    #[cfg(test)]
    pub(crate) fn from_files_eager(arena: &'a FindRsItemArenas, files: &[(std::path::PathBuf, &str)]) -> Self {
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
                if let Some(name) = crate::fs::crate_name_from_path_fallback(arena_path.as_path()).or_else(|| crate::fs::parse_crate_name_from_toml(content)) {
                    let ident_name = name;
                    let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
                    let allocated_ident = arena.syn_ident.alloc(ident);
                    // key by directory containing Cargo.toml (use root path "" when none)
                    let crate_dir: std::path::PathBuf = arena_path.parent().map(|p| p.to_path_buf()).unwrap_or(std::path::PathBuf::from(""));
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
                struct IdentCollector<'b> { bloom: &'b mut Bloom<Vec<u8>> }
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

    /// Return any cached crate ident if one exists (used as a fallback by callers).
    pub fn any_crate_ident(&self) -> Option<&'a syn::Ident> {
        self.crate_names.values().next().copied()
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

}

// Helper functions to mutate History<'a> safely while keeping arena lifetimes.
// These are small convenience wrappers used by providers/workspace wrappers so
// the complex lifetime-bearing types are manipulated in this module where
// `FsState` and `History` are defined.
pub(crate) fn insert_state_for_commit_from_files<'a>(history: &std::cell::RefCell<History<'a>>, arena: &'a FindRsItemArenas, commit: FullSha, files: &[std::path::PathBuf]) {
    let state = FsState::from_files_lazy(arena, files);
    let _ = history.borrow_mut().commits.insert(commit, state);
}

pub(crate) fn put_parsed_file_into_history<'a>(history: &std::cell::RefCell<History<'a>>, commit: &FullSha, path: &'a std::path::Path, file: &'a syn::File) -> Result<(), crate::fs::WorkspaceError> {
    let mut hist = history.borrow_mut();
    if let Some(state) = hist.commits.get_mut(commit) {
        state.put_parsed_file(path, file);
        Ok(())
    } else {
        Err(crate::fs::WorkspaceError::GitRefNotFound { git_ref: commit.to_string() })
    }
}

pub(crate) fn put_token_bloom_into_history<'a>(history: &std::cell::RefCell<History<'a>>, commit: &FullSha, path: &'a std::path::Path, bloom: Bloom<Vec<u8>>) -> Result<(), crate::fs::WorkspaceError> {
    let mut hist = history.borrow_mut();
    if let Some(state) = hist.commits.get_mut(commit) {
        state.put_token_bloom(path, bloom);
        Ok(())
    } else {
        Err(crate::fs::WorkspaceError::GitRefNotFound { git_ref: commit.to_string() })
    }
}

/// Parse raw file text into the provided arena, and insert the parsed AST and
/// its token bloom into `history` keyed by `commit`.
pub(crate) fn parse_and_insert_file_and_bloom<'a>(
    history: &std::cell::RefCell<History<'a>>,
    arena: &'a FindRsItemArenas,
    commit: &FullSha,
    path: &'a std::path::Path,
    text: &str,
) -> Result<&'a syn::File, crate::fs::WorkspaceError> {
    // Ensure an FsState exists for this commit
    if !history.borrow().commits.contains_key(commit) {
        insert_state_for_commit_from_files(history, arena, *commit, &[]);
    }

    // Parse
    let parsed = syn::parse_file(text).map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
    let allocated = arena.syn_file.alloc(parsed);
    let file_ref: &'a syn::File = &*allocated;

    // Insert parsed file into history
    put_parsed_file_into_history(history, commit, path, file_ref)?;

    // Build bloom filter
    let mut bloom = Bloom::new_for_fp_rate(64, 0.01);
    struct IdentCollector<'b> { bloom: &'b mut Bloom<Vec<u8>> }
    impl<'b> syn::visit::Visit<'_> for IdentCollector<'b> {
        fn visit_ident(&mut self, ident: &syn::Ident) {
            let bytes = ident.to_string().into_bytes();
            self.bloom.set(&bytes);
        }
    }
    let mut collector = IdentCollector { bloom: &mut bloom };
    syn::visit::visit_file(&mut collector, file_ref);

    put_token_bloom_into_history(history, commit, path, bloom)?;

    Ok(file_ref)
}

/// Unified Workspace wrapper over an IO-only FsProvider.
/// - 'repo: lifetime of repo-scoped arena-cached data (history)
/// - 'request: lifetime of request-scoped arena-cached data (current worktree)
pub struct Workspace<'repo, Fsp> {
    pub provider: Fsp,
    pub(crate) history: std::cell::RefCell<History<'repo>>,
}

/// Request-scoped view over a Workspace. Holds its own worktree cache with a
/// lifetime tied to the request arena.
pub struct RequestWorkspace<'repo, 'request, Fsp> {
    pub(crate) provider: &'request Fsp,
    pub(crate) history: &'request std::cell::RefCell<History<'repo>>,
    pub(crate) current_state: std::cell::RefCell<Option<FsState<'request>>>,
}

impl<'repo, Fsp> Workspace<'repo, Fsp>
where
    Fsp: FsProvider<'repo>,
{
    pub fn new(provider: Fsp) -> Self {
        Self {
            provider,
            history: std::cell::RefCell::new(History::default()),
        }
    }

    /// Create a request-scoped view over the same provider/history with a fresh worktree cache.
    pub fn with_request<'req, T, F>(&'repo self, f: F) -> T
    where
        'repo: 'req,
        F: FnOnce(RequestWorkspace<'repo, 'req, Fsp>) -> T,
    {
        let ws = RequestWorkspace {
            provider: &self.provider,
            history: &self.history,
            current_state: std::cell::RefCell::new(None),
        };
        f(ws)
    }

    /// Resolve an arbitrary git ref using the provider. Cache/prefix logic can be layered here later.
    pub fn resolve_ref(&self, git_ref: &str) -> Result<FullSha, WorkspaceError> {
        // Cache-first prefix resolution using known commit keys; fall back to provider
        crate::fs::resolve_ref_common(&self.history, git_ref, |r| {
            self.provider
                .resolve_ref_provider(r)
                .map(|full| full.to_hex_string())
        })
    }

    /// Get list of tracked files at a git ref; alloc paths into the provided repo arena and cache FsState.
    pub fn tracked_files_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<&'repo [PathBuf], WorkspaceError> {
        let full = self.resolve_ref(git_ref)?;
        if let Some(state) = self.history.borrow().commits.get(&full) {
            return Ok(state.file_names_sorted());
        }
        let files = self.provider
            .get_tracked_files_at_ref_provider(&full.to_hex_string())
            .map_err(|e| WorkspaceError::IoError { source: e })?;
        insert_state_for_commit_from_files(&self.history, arena, full, &files);
        Ok(self.history.borrow().commits.get(&full).unwrap().file_names_sorted())
    }

    /// Get parsed file contents at a git ref; parse + cache on miss (AST + bloom only).
    pub fn file_contents_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Result<&'repo syn::File, WorkspaceError> {
        let full = self.resolve_ref(git_ref)?;
        // Ensure state exists
        if !self.history.borrow().commits.contains_key(&full) {
            let files = self.provider
                .get_tracked_files_at_ref_provider(&full.to_hex_string())
                .map_err(|e| WorkspaceError::IoError { source: e })?;
            insert_state_for_commit_from_files(&self.history, arena, full, &files);
        }
        // Parsed cache hit
        if let Some(parsed) = self.history.borrow().commits.get(&full).and_then(|s| s.get_parsed_file(path)) {
            return Ok(parsed);
        }
        // Load and parse
        let content = self.provider
            .read_file_content_at_ref_provider(&full.to_hex_string(), path)
            .map_err(|e| WorkspaceError::IoError { source: e })?;
        let parsed_ref = parse_and_insert_file_and_bloom(&self.history, arena, &full, path, &content)?;
        Ok(parsed_ref)
    }
}

impl<'repo, 'request, Fsp> RequestWorkspace<'repo, 'request, Fsp>
where
    Fsp: FsProvider<'repo>,
    'repo: 'request,
{
    /// Worktree: tracked files snapshot (request-scoped).
    pub fn tracked_files_in_worktree(&self, arena: &'request FindRsItemArenas) -> Result<&'request [PathBuf], WorkspaceError> {
        if let Some(state) = &*self.current_state.borrow() {
            return Ok(state.file_names_sorted());
        }
        let files = self.provider
            .get_tracked_files_provider()
            .map_err(|e| WorkspaceError::IoError { source: e })?;
        let state = FsState::from_files_lazy(arena, &files);
        let ret = state.file_names_sorted();
        let _ = self.current_state.borrow_mut().insert(state);
        Ok(ret)
    }

    /// Worktree: parsed file contents with parse+cache-on-miss.
    pub fn file_contents_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Result<&'request syn::File, WorkspaceError> {
        if self.current_state.borrow().is_none() {
            let files = self.provider
                .get_tracked_files_provider()
                .map_err(|e| WorkspaceError::IoError { source: e })?;
            let state = FsState::from_files_lazy(arena, &files);
            let _ = self.current_state.borrow_mut().insert(state);
        }
        let mut cs_borrow = self.current_state.borrow_mut();
        let state = cs_borrow.as_mut().unwrap();
        if let Some(parsed) = state.get_parsed_file(path) {
            return Ok(parsed);
        }
        let content = self.provider
            .read_file_content_provider(path)
            .map_err(|e| WorkspaceError::IoError { source: e })?;
        // Parse and cache in request arena
        if let Ok(parsed_file) = syn::parse_file(&content) {
            let allocated = arena.syn_file.alloc(parsed_file);
            let allocated_ref: &'request syn::File = &*allocated;
            state.put_parsed_file(path, allocated_ref);
            // bloom
            let mut bloom = Bloom::new_for_fp_rate(64, 0.01);
            struct IdentCollector<'b> { bloom: &'b mut Bloom<Vec<u8>> }
            impl<'b> syn::visit::Visit<'_> for IdentCollector<'b> {
                fn visit_ident(&mut self, ident: &syn::Ident) { let bytes = ident.to_string().into_bytes(); self.bloom.set(&bytes); }
            }
            let mut collector = IdentCollector { bloom: &mut bloom };
            syn::visit::visit_file(&mut collector, allocated_ref);
            state.put_token_bloom(path, bloom);
            return Ok(allocated_ref);
        }
        Err(WorkspaceError::GitOperationFailed { message: "failed to parse worktree file".to_string() })
    }

    /// Worktree: return or compute-and-cache crate ident for a path.
    pub fn crate_name_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Option<&'request syn::Ident> {
        // Ensure current_state exists
        if self.current_state.borrow().is_none() {
            let files = self.provider.get_tracked_files_provider().ok()?;
            let state = FsState::from_files_lazy(arena, &files);
            let _ = self.current_state.borrow_mut().insert(state);
        }
        let mut cs_borrow = self.current_state.borrow_mut();
        let state = cs_borrow.as_mut().unwrap();
        if let Some(id) = state.get_crate_ident(path) {
            return Some(id);
        }
        // Try Cargo.toml upwards in worktree
        let mut current = path;
        while let Some(parent) = current.parent() {
            let cargo_toml = parent.join("Cargo.toml");
            if let Ok(content) = self.provider.read_file_content_provider(&cargo_toml)
                && let Some(name) = crate::fs::parse_crate_name_from_toml(&content)
            {
                let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
                let allocated = arena.syn_ident.alloc(ident);
                state.put_crate_ident(parent, allocated);
                return Some(allocated);
            }
            current = parent;
        }
        // Fallback to path-based heuristic
        if let Some(name) = crate::fs::crate_name_from_path_fallback(path) {
            let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
            let allocated = arena.syn_ident.alloc(ident);
            let crate_dir = path.parent().map(|p| p.to_path_buf()).unwrap_or(std::path::PathBuf::from(""));
            state.put_crate_ident(crate_dir.as_path(), allocated);
            return Some(allocated);
        }
        None
    }

    /// Worktree: return or compute-and-cache module ident for a path.
    pub fn module_ident_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Option<&'request syn::Ident> {
        // Ensure current_state exists
        if self.current_state.borrow().is_none() {
            let files = self.provider.get_tracked_files_provider().ok()?;
            let state = FsState::from_files_lazy(arena, &files);
            let _ = self.current_state.borrow_mut().insert(state);
        }
        let mut cs_borrow = self.current_state.borrow_mut();
        let state = cs_borrow.as_mut().unwrap();
        if let Some(id) = state.get_module_ident(path) {
            return Some(id);
        }
        if let Some(ident_name) = crate::fs::module_name_from_path(path) {
            let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
            let allocated = arena.syn_ident.alloc(ident);
            state.put_module_ident(path, allocated);
            return Some(allocated);
        }
        None
    }
}

impl<'repo, Fsp> Workspace<'repo, Fsp>
where
    Fsp: FsProvider<'repo>,
{
    /// At-ref: return or compute-and-cache crate ident for a path at ref.
    pub fn crate_name_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Option<&'repo syn::Ident> {
        let full = self.resolve_ref(git_ref).ok()?;
        // Ensure state exists
        if !self.history.borrow().commits.contains_key(&full) {
            let files = self.provider.get_tracked_files_at_ref_provider(&full.to_hex_string()).ok()?;
            insert_state_for_commit_from_files(&self.history, arena, full, &files);
        }
        // Try cached first
        if let Some(state) = self.history.borrow().commits.get(&full)
            && let Some(id) = state.get_crate_ident(path)
        { return Some(id); }
        if let Some(state) = self.history.borrow().commits.get(&full)
            && let Some(id) = state.any_crate_ident()
        { return Some(id); }
        // Try reading Cargo.toml upwards at ref
        let mut current = path;
        while let Some(parent) = current.parent() {
            let cargo = parent.join("Cargo.toml");
            if let Ok(content) = self.provider.read_file_content_at_ref_provider(&full.to_hex_string(), &cargo)
                && let Some(name) = crate::fs::parse_crate_name_from_toml(&content)
            {
                let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
                let allocated = arena.syn_ident.alloc(ident);
                if let Some(state_mut) = self.history.borrow_mut().commits.get_mut(&full) {
                    state_mut.put_crate_ident(parent, allocated);
                }
                return Some(allocated);
            }
            current = parent;
        }
        // Fallback to path-based heuristic
        if let Some(name) = crate::fs::crate_name_from_path_fallback(path) {
            let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
            let allocated = arena.syn_ident.alloc(ident);
            let crate_dir_key = path.parent().and_then(|p| if p.file_name() == Some(std::ffi::OsStr::new("src")) { p.parent().map(|pp| pp.to_path_buf()) } else { None }).unwrap_or(std::path::PathBuf::from(""));
            if let Some(state_mut) = self.history.borrow_mut().commits.get_mut(&full) {
                state_mut.put_crate_ident(crate_dir_key.as_path(), allocated);
            }
            return Some(allocated);
        }
        None
    }

    /// At-ref: return or compute-and-cache module ident for a path at ref.
    pub fn module_ident_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Option<&'repo syn::Ident> {
        let full = self.resolve_ref(git_ref).ok()?;
        // Ensure state exists
        if !self.history.borrow().commits.contains_key(&full) {
            let files = self.provider.get_tracked_files_at_ref_provider(&full.to_hex_string()).ok()?;
            insert_state_for_commit_from_files(&self.history, arena, full, &files);
        }
        if let Some(state) = self.history.borrow().commits.get(&full)
            && let Some(id) = state.get_module_ident(path)
        { return Some(id); }
        if let Some(ident_name) = crate::fs::module_name_from_path(path) {
            let ident = syn::Ident::new(&ident_name, proc_macro2::Span::call_site());
            let allocated = arena.syn_ident.alloc(ident);
            if let Some(state_mut) = self.history.borrow_mut().commits.get_mut(&full) {
                state_mut.put_module_ident(path, allocated);
            }
            return Some(allocated);
        }
        None
    }
}
