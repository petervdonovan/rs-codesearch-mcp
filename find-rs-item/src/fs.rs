use std::path::Path;
use std::collections::HashMap;

use bumpalo::Bump;

pub trait Workspace<'request> {
    fn tracked_files_at_ref<'repo: 'request>(&'repo self, git_ref: &str) -> &'repo [std::path::PathBuf];
    fn file_contents_at_ref<'repo: 'request>(&'repo self) -> &'repo str;
    fn tracked_files_in_tree(&self, git_ref: &str) -> &'request [std::path::PathBuf];
    fn file_contents_in_tree(&self) -> &'request str;
}

pub struct MockWorkspace<'bak> {
    arena: &'bak Bump,
    pub commits: HashMap<String, String>,
}
