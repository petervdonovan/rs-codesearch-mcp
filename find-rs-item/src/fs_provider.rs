use crate::full_sha::FullSha;

// FsProvider: lightweight abstraction for filesystem/git access (reads, ls-files, resolve refs).
// Extracted into its own module so implementations can live nearby (physical/in-memory)
// while keeping the trait public to other crate modules.
pub(crate) trait FsProvider<'repo> {
    fn get_tracked_files_provider(&self) -> Result<Vec<std::path::PathBuf>, std::io::Error>;
    fn get_tracked_files_at_ref_provider(&self, git_ref: &str) -> Result<Vec<std::path::PathBuf>, std::io::Error>;
    fn read_file_content_provider(&self, path: &std::path::Path) -> Result<String, std::io::Error>;
    fn read_file_content_at_ref_provider(&self, git_ref: &str, path: &std::path::Path) -> Result<String, std::io::Error>;
    fn resolve_ref_provider(&self, git_ref: &str) -> Result<FullSha, crate::fs::WorkspaceError>;
}
