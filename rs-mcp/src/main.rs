//! MCP server exposing find tools for Rust projects.
//!
//! This server implements two tools over the MCP protocol:
//! - `find_in_worktree`: search the current worktree for Rust items matching a query.
//! - `find_at_ref`: search the repository at a specific git ref (commit) for matches.
//!
//! Inputs are JSON objects shaped by `FindRequest` and `FindAtRefRequest`; outputs are
//! JSON arrays of `FileResult` items containing the file path and textual matches.

use rmcp::{
    Json, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::Parameters},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use bumpalo::Bump;
use find_rs_item::fs::{fs_find_at_ref, fs_find_in_worktree};
use find_rs_item::{Query, physicalfs::PhysicalWorkspace};
use glob::Pattern;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

const DEFAULT_PATTERN_STR: &str = "**/*.rs";

/// Parameters for `find_in_worktree`.
///
/// - `pattern`: a glob pattern (defaults to "src/**") selecting which files to search.
/// - `query`: a textual query parsed by the library's `Query` type.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindRequest {
    pub pattern: Option<String>,
    pub query: String,
}

/// Parameters for `find_at_ref`.
///
/// - `git_ref`: the git revision (commit hash / ref) to read from.
/// - `pattern`: glob for files to include (defaults to "src/**").
/// - `query`: the textual query to run against parsed Rust files.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindAtRefRequest {
    pub git_ref: String,
    pub pattern: Option<String>,
    pub query: String,
}

/// Single-file search results returned by both tools.
///
/// - `file`: the file path (relative to repo root).
/// - `matches`: textual representations of the search hits in that file.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FileResult {
    pub file: String,
    pub matches: Vec<String>,
}

pub struct FindServer<'a> {
    tool_router: ToolRouter<Self>,
    /// Reference to a shared, thread-safe arena that can be used to cache long-lived data.
    pub repo_arena: Mutex<&'a mut Bump>,
    /// Thread-safe cache that can store precomputed, owned results between requests.
    pub cache: Mutex<HashMap<String, Vec<FileResult>>>,
}

#[tool_handler(router = self.tool_router)]
impl<'a: 'static> rmcp::ServerHandler for FindServer<'a> {}

#[tool_router(router = tool_router)]
impl<'a: 'static> FindServer<'a> {
    /// Create a new `FindServer` borrowing the provided `repo_arena`.
    ///
    /// The arena reference is stored on the server and may be reused across requests
    /// for caching long-lived parsed state. Use with care: long-lived arenas grow
    /// until dropped.
    /// Construct a `FindServer`, passing a reference to a shared, thread-safe
    /// arena (`Arc<Mutex<Bump>>`). The function accepts a reference to the Arc
    /// so we retain the requested 'a lifetime parameter in the type.
    pub fn new(repo_arena_ref: &'a mut Bump) -> Self {
        let cache = Mutex::new(HashMap::new());
        Self {
            tool_router: Self::tool_router(),
            repo_arena: Mutex::new(repo_arena_ref),
            cache,
        }
    }

    /// Search the current worktree for items matching the query.
    #[tool(
        name = "find_in_worktree",
        description = "Find Rust items in current worktree"
    )]
    pub async fn find_in_worktree(
        &self,
        params: Parameters<FindRequest>,
    ) -> Result<Json<Vec<FileResult>>, String> {
        // Build glob pattern and query
        let pattern_str = params
            .0
            .pattern
            .clone()
            .unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
        let glob = Pattern::new(&pattern_str).map_err(|e| format!("bad pattern: {}", e))?;
        let query = Query::new(&params.0.query).map_err(|e| format!("bad query: {}", e))?;

        // Create a workspace rooted at repo root
        let workspace = PhysicalWorkspace::new(get_repo_root());

        // Request-scoped arena
        let arena = Bump::new();

        // Use the fs helper to perform the search
        let (_workspace, result) =
            workspace.handle_request(|ws| match fs_find_in_worktree(&arena, ws, &glob, &query) {
                Ok(fs_results) => {
                    let out: Vec<FileResult> = fs_results
                        .into_iter()
                        .map(|r| {
                            let matches = r.results.into_iter().map(|s| s.to_string()).collect();
                            FileResult {
                                file: r.file.display().to_string(),
                                matches,
                            }
                        })
                        .collect();
                    Ok(out)
                }
                Err(e) => Err(format!("workspace error: {}", e)),
            });

        result.map(Json)
    }

    /// Search files at a specific git ref
    #[tool(
        name = "find_at_ref",
        description = "Find Rust items at specific git ref"
    )]
    pub async fn find_at_ref(
        &self,
        params: Parameters<FindAtRefRequest>,
    ) -> Result<Json<Vec<FileResult>>, String> {
        let pattern_str = params
            .0
            .pattern
            .clone()
            .unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
        let glob = Pattern::new(&pattern_str).map_err(|e| format!("bad pattern: {}", e))?;
        let query = Query::new(&params.0.query).map_err(|e| format!("bad query: {}", e))?;

        // Create workspace for repo
        let workspace = PhysicalWorkspace::new(get_repo_root());

        // Repo-scoped arena for historical reads
        let repo_arena = Bump::new();

        // Use the fs helper for historical search
        let (_workspace, result) = workspace.handle_request(|ws| {
            match fs_find_at_ref(&repo_arena, ws, &params.0.git_ref, &glob, &query) {
                Ok(fs_results) => {
                    let out: Vec<FileResult> = fs_results
                        .into_iter()
                        .map(|r| {
                            let matches = r.results.into_iter().map(|s| s.to_string()).collect();
                            FileResult {
                                file: r.file.display().to_string(),
                                matches,
                            }
                        })
                        .collect();
                    Ok(out)
                }
                Err(e) => Err(format!("workspace error: {}", e)),
            }
        });

        result.map(Json)
    }

    #[tool(name = "get_info", description = "Get server info")]
    pub async fn get_info(&self) -> String {
        "find-rs-item MCP server".to_string()
    }
}

fn get_repo_root() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("Starting find-rs-item MCP server...");

    let repo_arena = Bump::new();
    let leaked_arena = Box::leak(Box::new(repo_arena));
    let server = FindServer::new(leaked_arena);

    // Print available tools and schemas for debugging
    eprintln!("Tool schemas:");
    for tool in server.tool_router.list_all() {
        eprintln!(
            "- {}: {}",
            tool.name,
            tool.description.clone().unwrap_or_default()
        );
        if let Some(schema) = &tool.output_schema {
            eprintln!(
                "  Output schema: {}",
                serde_json::to_string_pretty(schema).unwrap_or_default()
            );
        }
    }

    let service = server.serve(stdio()).await?;
    service.waiting().await?;

    Ok(())
}
