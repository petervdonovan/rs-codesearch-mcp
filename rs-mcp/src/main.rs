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

use find_rs_item::FindRsItemArenas;
use find_rs_item::fs::{fs_find_at_ref, fs_find_in_worktree};
use find_rs_item::{Query, physicalfs::PhysicalWorkspace};
// yoke not needed in actor design
use std::sync::mpsc::{channel, Sender};
use tokio::sync::oneshot;
// glob::Pattern not needed in actor-forwarding server
use std::path::PathBuf;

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

pub enum ActorRequest {
    FindInWorktree {
        pattern: String,
        query: String,
        resp: oneshot::Sender<Result<Vec<FileResult>, String>>,
    },
    FindAtRef {
        git_ref: String,
        pattern: String,
        query: String,
        resp: oneshot::Sender<Result<Vec<FileResult>, String>>,
    },
}

pub struct FindServer {
    tool_router: ToolRouter<Self>,
    actor_tx: Sender<ActorRequest>,
}

#[tool_handler(router = self.tool_router)]
impl rmcp::ServerHandler for FindServer {}

#[tool_router(router = tool_router)]
impl FindServer {
    /// Create a new `FindServer` borrowing the provided `repo_arena`.
    ///
    /// The arena reference is stored on the server and may be reused across requests
    /// for caching long-lived parsed state. Use with care: long-lived arenas grow
    /// until dropped.
    /// Construct a `FindServer`, passing a reference to a shared, thread-safe
    /// arena (`Arc<Mutex<Bump>>`). The function accepts a reference to the Arc
    /// so we retain the requested 'a lifetime parameter in the type.
    pub fn new(actor_tx: Sender<ActorRequest>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            actor_tx,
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
    let pattern_str = params.0.pattern.clone().unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
    let (resp_tx, resp_rx) = oneshot::channel();
    let req = ActorRequest::FindInWorktree { pattern: pattern_str, query: params.0.query.clone(), resp: resp_tx };
    self.actor_tx.send(req).map_err(|e| format!("actor send error: {}", e))?;
    let result = tokio::task::block_in_place(|| resp_rx.blocking_recv()).map_err(|_| "actor response cancelled".to_string())?;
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
    let pattern_str = params.0.pattern.clone().unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
    let (resp_tx, resp_rx) = oneshot::channel();
    let req = ActorRequest::FindAtRef { git_ref: params.0.git_ref.clone(), pattern: pattern_str, query: params.0.query.clone(), resp: resp_tx };
    self.actor_tx.send(req).map_err(|e| format!("actor send error: {}", e))?;
    let result = tokio::task::block_in_place(|| resp_rx.blocking_recv()).map_err(|_| "actor response cancelled".to_string())?;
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

fn handle_find_in_worktree<'repo,'req>(arena: &'repo FindRsItemArenas, workspace: &PhysicalWorkspace<'repo, 'req>, pattern: &str, query: &str) -> Result<Vec<FileResult>, String>
where 'repo: 'req
{
    let glob = glob::Pattern::new(pattern).map_err(|e| format!("bad pattern: {}", e))?;
    let q = Query::new(query).map_err(|e| format!("bad query: {}", e))?;
    fs_find_in_worktree(arena, workspace, &glob, &q)
        .map_err(|e| format!("{}", e))
        .map(|fs_results| fs_results.into_iter().map(|r| FileResult { file: r.file.display().to_string(), matches: r.results.into_iter().map(|s| s.to_string()).collect() }).collect())
}

fn handle_find_at_ref<'repo,'req>(arena: &'repo FindRsItemArenas, workspace: &PhysicalWorkspace<'repo, 'req>, git_ref: &str, pattern: &str, query: &str) -> Result<Vec<FileResult>, String>
where 'repo: 'req
{
    let glob = glob::Pattern::new(pattern).map_err(|e| format!("bad pattern: {}", e))?;
    let q = Query::new(query).map_err(|e| format!("bad query: {}", e))?;
    fs_find_at_ref(arena, workspace, git_ref, &glob, &q)
        .map_err(|e| format!("{}", e))
        .map(|fs_results| fs_results.into_iter().map(|r| FileResult { file: r.file.display().to_string(), matches: r.results.into_iter().map(|s| s.to_string()).collect() }).collect())
}

fn actor_loop(rx: std::sync::mpsc::Receiver<ActorRequest>) {
    let arena_box = Box::new(FindRsItemArenas::new());
    let mut workspace = PhysicalWorkspace::new(get_repo_root());
    for msg in rx.iter() {
        match msg {
            ActorRequest::FindInWorktree { pattern, query, resp } => {
                let arena_ref: &FindRsItemArenas = &arena_box;
                let res = workspace.handle_request(|ws| handle_find_in_worktree(arena_ref, ws, &pattern, &query));
                let _ = resp.send(res);
            }
            ActorRequest::FindAtRef { git_ref, pattern, query, resp } => {
                let arena_ref: &FindRsItemArenas = &arena_box;
                let res = workspace.handle_request(|ws| handle_find_at_ref(arena_ref, ws, &git_ref, &pattern, &query));
                let _ = resp.send(res);
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("Starting find-rs-item MCP server...");

    // Create an mpsc channel and spawn a single-threaded actor that owns the arena and workspace.
    let (tx, rx) = channel::<ActorRequest>();
    std::thread::spawn(move || actor_loop(rx));

    let server = FindServer::new(tx);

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
