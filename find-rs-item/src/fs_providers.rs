use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use crate::fs_provider::FsProvider;
use crate::full_sha::FullSha;

/// Real filesystem + git provider. Only responsible for IO (git, fs).
pub struct PhysicalFs {
    pub repo_root: PathBuf,
}

impl PhysicalFs {
    pub fn new(repo_root: PathBuf) -> Self {
        Self { repo_root }
    }
}

impl<'repo> FsProvider<'repo> for PhysicalFs {
    fn get_tracked_files_provider(&self) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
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

    fn get_tracked_files_at_ref_provider(
        &self,
        git_ref: &str,
    ) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
        let output = Command::new("git")
            .args(["ls-tree", "-r", "--name-only", git_ref, "."])
            .current_dir(&self.repo_root)
            .output()?;

        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "git ls-tree command failed for ref: {}",
                git_ref
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let files = stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(std::path::PathBuf::from)
            .collect();

        Ok(files)
    }

    fn read_file_content_provider(&self, path: &std::path::Path) -> Result<String, std::io::Error> {
        // Normalize to repo-root-relative
        let rel = if path.is_absolute() {
            if let Ok(stripped) = path.strip_prefix(&self.repo_root) {
                stripped.to_path_buf()
            } else {
                return Err(std::io::Error::other("absolute path outside repo root"));
            }
        } else {
            path.to_path_buf()
        };
        let full_path = self.repo_root.join(rel);
        std::fs::read_to_string(full_path)
    }

    fn read_file_content_at_ref_provider(
        &self,
        git_ref: &str,
        path: &std::path::Path,
    ) -> Result<String, std::io::Error> {
        // Normalize to repo-root-relative string
        let rel = if path.is_absolute() {
            if let Ok(stripped) = path.strip_prefix(&self.repo_root) {
                stripped.to_path_buf()
            } else {
                return Err(std::io::Error::other("absolute path outside repo root"));
            }
        } else {
            path.to_path_buf()
        };
        let path_str = rel.to_string_lossy();
        let git_path = format!("{}:./{}", git_ref, path_str);

        let output = Command::new("git")
            .args(["show", &git_path])
            .current_dir(&self.repo_root)
            .output()?;

        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "git show command failed for {}:./{}",
                git_ref, path_str
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    fn resolve_ref_provider(&self, git_ref: &str) -> Result<FullSha, crate::fs::WorkspaceError> {
        // run git rev-parse to resolve
        let output = Command::new("git")
            .args(["rev-parse", "--verify", git_ref])
            .current_dir(&self.repo_root)
            .output()
            .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed {
                message: e.to_string(),
            })?;

        if !output.status.success() {
            return Err(crate::fs::WorkspaceError::GitRefNotFound {
                git_ref: git_ref.to_string(),
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let resolved = stdout.to_string();
        <FullSha as std::str::FromStr>::from_str(resolved.trim())
            .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e })
    }
}

/// Simple in-memory mock filesystem provider for tests. Stores owned Strings.
pub struct MockFs {
    pub files: HashMap<std::path::PathBuf, String>,
    pub commits: HashMap<FullSha, Vec<std::path::PathBuf>>, // tracked files per commit
    pub commit_contents: HashMap<FullSha, HashMap<std::path::PathBuf, String>>, // historical contents
}

impl Default for MockFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MockFs {
    pub fn new() -> Self {
        Self {
            files: HashMap::new(),
            commits: HashMap::new(),
            commit_contents: HashMap::new(),
        }
    }
}

impl<'repo> FsProvider<'repo> for MockFs {
    fn get_tracked_files_provider(&self) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
        let mut v: Vec<_> = self.files.keys().cloned().collect();
        v.sort();
        Ok(v)
    }

    fn get_tracked_files_at_ref_provider(
        &self,
        git_ref: &str,
    ) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
        if let Ok(full) = <FullSha as std::str::FromStr>::from_str(git_ref) {
            if let Some(list) = self.commits.get(&full) {
                return Ok(list.clone());
            }
            return Err(std::io::Error::other("commit not found"));
        }
        Err(std::io::Error::other("invalid commit hex"))
    }

    fn read_file_content_provider(&self, path: &std::path::Path) -> Result<String, std::io::Error> {
        if let Some(s) = self.files.get(path) {
            Ok(s.clone())
        } else {
            Err(std::io::Error::other("file not found"))
        }
    }

    fn read_file_content_at_ref_provider(
        &self,
        git_ref: &str,
        path: &std::path::Path,
    ) -> Result<String, std::io::Error> {
        if let Ok(full) = <FullSha as std::str::FromStr>::from_str(git_ref) {
            if let Some(map) = self.commit_contents.get(&full)
                && let Some(s) = map.get(path)
            {
                return Ok(s.clone());
            }
            return Err(std::io::Error::other("file not found at ref in mock"));
        }
        Err(std::io::Error::other("invalid commit hex"))
    }

    fn resolve_ref_provider(&self, git_ref: &str) -> Result<FullSha, crate::fs::WorkspaceError> {
        // If it's a full sha, validate it
        if git_ref.len() == 40 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            return <FullSha as std::str::FromStr>::from_str(git_ref)
                .map_err(|e| crate::fs::WorkspaceError::GitOperationFailed { message: e });
        }
        // Try to match prefix in commits
        if git_ref.len() >= 5 && git_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            let mut matches: Vec<FullSha> = Vec::new();
            for key in self.commits.keys() {
                if let Ok(true) = key.matches_prefix_nibbles(git_ref) {
                    matches.push(*key);
                }
            }
            if matches.len() == 1 {
                return Ok(matches[0]);
            }
        }
        Err(crate::fs::WorkspaceError::GitRefNotFound {
            git_ref: git_ref.to_string(),
        })
    }
}
