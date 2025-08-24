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

    fn file_contents_at_ref(&self, arena: &'repo FindRsItemArenas, git_ref: &str, path: &'repo std::path::Path) -> Result<&'repo str, crate::fs::WorkspaceError> {
        let full = self.resolve_ref(arena, git_ref)?;
        if let Some(files) = self.cache.borrow_mut().cached_files.commits.get_mut(&full) {
            if let Some(file) = files.get_file_content(path) {
                Ok(file)
            } else {
                let full_hex = full.to_hex_string();
                let content = self.read_file_content_at_ref(full_hex.as_str(), path)
                    .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e.to_string() })?;
                // store the content string in arena and return a &str
                let stored = arena.str_alloc.alloc(content);
                let stored_str: &str = stored.as_str();
                files.put_file_content(path, stored_str);
                Ok(stored_str)
            }
        } else {
            self.tracked_files_at_ref(arena, git_ref)?;
            self.file_contents_at_ref(arena, git_ref, path)
        }
    }

    fn resolve_ref(&self, _arena: &'repo FindRsItemArenas, git_ref: &str) -> Result<FullSha, crate::fs::WorkspaceError> {
        // If it already looks like a full SHA, validate and return it.
        if git_ref.len() == 40 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            return <FullSha as std::str::FromStr>::from_str(git_ref).map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e });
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

    fn file_contents_in_worktree(&self, arena: &'request FindRsItemArenas, path: &'request std::path::Path) -> Result<&'request str, crate::fs::WorkspaceError> {
        let content = self.read_file_content(path)
            .map_err(|e| crate::fs::WorkspaceError::IoError { source: e })?;
        let stored = arena.str_alloc.alloc(content);
        Ok(stored.as_str())
    }
}
