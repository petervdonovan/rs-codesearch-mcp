use std::cell::{RefCell};
use std::process::Command;

use crate::fs::{InMemoryWorkspace, Workspace};
use crate::full_sha::FullSha;
use crate::FindRsItemArenas;

/// Physical workspace backed by actual filesystem, with in-memory caching.
pub struct PhysicalWorkspace<'repo, 'request> {
    repo_root: std::path::PathBuf,
    cache: RefCell<InMemoryWorkspace<'repo, 'request>>,
}

impl<'repo> PhysicalWorkspace<'repo, 'static> {
    /// Create a new physical workspace rooted at the given directory.
    pub fn new(repo_root: std::path::PathBuf) -> Self {
        Self { repo_root, cache: Default::default() }
    }
}

impl<'repo, 'request> PhysicalWorkspace<'repo, 'request> {
    /// Execute a function with a nested request scope, preserving repository-level cache.
    /// Returns both the updated workspace and the function result.
    pub fn handle_request<'subrequest, F: FnOnce(&PhysicalWorkspace<'repo, 'subrequest>) -> T, T>(&mut self, f: F) -> T {
        // Create a nested workspace for the request using the repo-level cached files
        let nested = PhysicalWorkspace {
            repo_root: self.repo_root.clone(),
            cache: RefCell::new(InMemoryWorkspace { 
                current_state: Default::default(), 
                cached_files: self.cache.take().cached_files 
            })
        };

        // Run the user callback against the nested request-scoped workspace
        let t = f(&nested);

        // Restore repo-level cache by swapping fields back
        let restored = PhysicalWorkspace {
            repo_root: nested.repo_root,
            cache: RefCell::new(InMemoryWorkspace { 
                current_state: self.cache.take().current_state, 
                cached_files: nested.cache.take().cached_files 
            })
        };

        // Replace self's fields with the restored values
        self.repo_root = restored.repo_root;
        self.cache = restored.cache;

        t
    }

    /// Clear repository-level cached data (historical commits and current_state).
    /// This is used by the server actor to free memory when pressure is high.
    pub fn clear_repo_cache(&mut self) {
        self.cache = Default::default();
    }

    /// Get tracked files using git ls-files command
    fn get_tracked_files(&self) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
        let output = Command::new("git")
            .args(["ls-files", "--cached", "--others", "--exclude-standard"])
            .current_dir(&self.repo_root)
            .output()?;
            
        if !output.status.success() {
            return Err(std::io::Error::other("git ls-files command failed"));
        }
        
        let stdout = String::from_utf8_lossy(&output.stdout);
        let files = stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(std::path::PathBuf::from)
            .collect();
            
        Ok(files)
    }

    /// Get tracked files at a specific git ref using git ls-tree
    fn get_tracked_files_at_ref(&self, git_ref: &str) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
        let output = Command::new("git")
            .args(["ls-tree", "-r", "--name-only", git_ref, "."])
            .current_dir(&self.repo_root)
            .output()?;
            
        if !output.status.success() {
            return Err(std::io::Error::other(format!("git ls-tree command failed for ref: {}", git_ref)));
        }
        
        let stdout = String::from_utf8_lossy(&output.stdout);
        let files = stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(std::path::PathBuf::from)
            .collect();
            
        Ok(files)
    }

    /// Read file content from disk
    fn read_file_content(&self, path: &std::path::Path) -> Result<String, std::io::Error> {
        let full_path = self.repo_root.join(path);
        std::fs::read_to_string(full_path)
    }

    /// Read file content at a specific git ref using git show
    fn read_file_content_at_ref(&self, git_ref: &str, path: &std::path::Path) -> Result<String, std::io::Error> {
        let path_str = path.to_string_lossy();
        let git_path = format!("{}:./{}", git_ref, path_str);
        
        let output = Command::new("git")
            .args(["show", &git_path])
            .current_dir(&self.repo_root)
            .output()?;
            
        if !output.status.success() {
            return Err(std::io::Error::other(format!("git show command failed for {}:./{}", git_ref, path_str)));
        }
        
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

impl<'repo: 'request, 'request> Workspace<'repo, 'request> for PhysicalWorkspace<'repo, 'request> {
    fn tracked_files_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<&'repo [std::path::PathBuf], crate::fs::WorkspaceError> {
        // Resolve the requested ref to a canonical full SHA and use that as the cache key.
        let full = self.resolve_ref(arena, git_ref)?;
        if let Some(files) = self.cache.borrow_mut().cached_files.commits.get(&full) {
            Ok(files.file_names_sorted())
        } else {
            let full_hex = full.to_hex_string();
            let tracked_files = self.get_tracked_files_at_ref(full_hex.as_str())
                .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
            let ret = tracked_files; // we'll pass slice of PathBuf to from_files_lazy which will allocate
            self.cache.borrow_mut().cached_files.commits.insert(full.clone(), crate::fs::FsState::from_files_lazy(arena, &ret));
            self.tracked_files_at_ref(arena, git_ref)
        }
    }

    fn file_contents_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Result<&'repo syn::File, crate::fs::WorkspaceError> {
        let full = self.resolve_ref(arena, git_ref)?;
        // Ensure we have an FsState entry
        if self.cache.borrow().cached_files.commits.get(&full).is_none() {
            let full_hex = full.to_hex_string();
            let tracked_files = self.get_tracked_files_at_ref(full_hex.as_str())
                .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
            self.cache.borrow_mut().cached_files.commits.insert(full.clone(), crate::fs::FsState::from_files_lazy(arena, &tracked_files));
        }

        let mut cache_ref = self.cache.borrow_mut();
        let state = cache_ref.cached_files.commits.get_mut(&full).unwrap();

        if let Some(parsed) = state.get_parsed_file(path) {
            return Ok(parsed);
        }

        // Need to load and parse from git
        let full_hex = full.to_hex_string();
        let content = self.read_file_content_at_ref(full_hex.as_str(), path)
            .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;

    // No raw text caching; only cache parsed AST and bloom

        if let Ok(parsed_file) = syn::parse_file(&content) {
            let allocated = arena.syn_file.alloc(parsed_file);
            let allocated_ref: &'repo syn::File = &*allocated;
            state.put_parsed_file(path, allocated_ref);

            // Build bloom filter of identifiers
            let mut bloom = bloomfilter::Bloom::new_for_fp_rate(64, 0.01);
            struct IdentCollector<'b> { bloom: &'b mut bloomfilter::Bloom<Vec<u8>> }
            impl<'b> syn::visit::Visit<'_> for IdentCollector<'b> {
                fn visit_ident(&mut self, ident: &syn::Ident) {
                    let bytes = ident.to_string().into_bytes();
                    self.bloom.set(&bytes);
                }
            }
            let mut collector = IdentCollector { bloom: &mut bloom };
            syn::visit::visit_file(&mut collector, allocated);
            state.put_token_bloom(path, bloom);

            Ok(allocated_ref)
        } else {
            Err(crate::fs::WorkspaceError::GitOperationFailed { message: "failed to parse file from git".to_string() })
        }
    }

    fn resolve_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<FullSha, crate::fs::WorkspaceError> {
        // If it already looks like a full SHA, validate and return it.
        if git_ref.len() == 40 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            return <FullSha as std::str::FromStr>::from_str(git_ref).map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e });
        }

        // If this looks like a hex prefix and is at least 5 hex chars long, we can
        // attempt a cache-only resolution using known commit SHAs to avoid calling
        // out to `git`. With ~1000 commits, a 5-hex-char prefix gives sufficiently
        // low collision probability (< 1/1000) to be safe as a heuristic.
        if git_ref.len() >= 5 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            let mut matches: Vec<FullSha> = Vec::new();
            for key in self.cache.borrow().cached_files.commits.keys() {
                if let Ok(true) = key.matches_prefix_nibbles(git_ref) {
                    matches.push(*key);
                }
            }
            if matches.len() == 1 {
                return Ok(matches[0]);
            }
            // If 0 or >1 matches, fall through to git to be correct.
        }

        // Use `git rev-parse --verify` to resolve the ref (accepts prefixes/branches/HEAD).
        let output = Command::new("git")
            .args(["rev-parse", "--verify", git_ref])
            .current_dir(&self.repo_root)
            .output()
            .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;

        if !output.status.success() {
            return Err(crate::fs::WorkspaceError::GitRefNotFound { git_ref: git_ref.to_string() });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let resolved = stdout.trim();
    <FullSha as std::str::FromStr>::from_str(resolved).map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e })
    }

    fn tracked_files_in_worktree(&self, arena: &'request FindRsItemArenas) -> Result<&'request [std::path::PathBuf], crate::fs::WorkspaceError> {
        if let Some(files) = &self.cache.borrow().current_state {
            Ok(files.file_names_sorted())
        } else {
            let tracked_files = self.get_tracked_files()
                .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
            let new_state = crate::fs::FsState::from_files_lazy(arena, &tracked_files);
            let result = new_state.file_names_sorted();
            let _ = self.cache.borrow_mut().current_state.insert(new_state);
            Ok(result)
        }
    }

    fn file_contents_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Result<&'request syn::File, crate::fs::WorkspaceError> {
        // Ensure current_state exists
        if self.cache.borrow().current_state.is_none() {
            let tracked_files = self.get_tracked_files()
                .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
            let new_state = crate::fs::FsState::from_files_lazy(arena, &tracked_files);
            let _ = self.cache.borrow_mut().current_state.insert(new_state);
        }

        let mut cache_ref = self.cache.borrow_mut();
        let state = cache_ref.current_state.as_mut().unwrap();

        if let Some(parsed) = state.get_parsed_file(path) {
            return Ok(parsed);
        }

        let content = self.read_file_content(path)
            .map_err(|e| crate::fs::WorkspaceError::IoError { source: e })?;

    // No raw text caching for worktree files; only cache parsed AST and bloom

        if let Ok(parsed_file) = syn::parse_file(&content) {
            let allocated = arena.syn_file.alloc(parsed_file);
            let allocated_ref: &'request syn::File = &*allocated;
            state.put_parsed_file(path, allocated_ref);

            // build bloom
            let mut bloom = bloomfilter::Bloom::new_for_fp_rate(64, 0.01);
            struct IdentCollector<'b> { bloom: &'b mut bloomfilter::Bloom<Vec<u8>> }
            impl<'b> syn::visit::Visit<'_> for IdentCollector<'b> {
                fn visit_ident(&mut self, ident: &syn::Ident) {
                    let bytes = ident.to_string().into_bytes();
                    self.bloom.set(&bytes);
                }
            }
            let mut collector = IdentCollector { bloom: &mut bloom };
            syn::visit::visit_file(&mut collector, allocated);
            state.put_token_bloom(path, bloom);

            Ok(allocated_ref)
        } else {
            Err(crate::fs::WorkspaceError::IoError { source: std::io::Error::other("failed to parse worktree file") })
        }
    }

    // file_text_at_ref removed: raw text caching not used
}
