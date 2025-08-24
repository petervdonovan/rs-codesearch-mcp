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
use yoke::Yoke;
use std::sync::Arc;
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

pub struct FindServer {
    tool_router: ToolRouter<Self>,
    /// Thread-safe storage for a yoked tuple (&arena, PhysicalWorkspace) together with its owning arena.
    pub yoked: Mutex<Option<Yoke<(&'static FindRsItemArenas, PhysicalWorkspace<'static>), Box<FindRsItemArenas>>>>,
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
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
            yoked: Mutex::new(None),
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

        // Lock the yoked workspace and use it
        let mut maybe_yoked = self.yoked.lock().unwrap();
        let result = if let Some(yoke) = maybe_yoked.as_mut() {
            // Get mutable access to the yoked output: (&arena, PhysicalWorkspace)
            let out = yoke.get_mut();
            let arena: &FindRsItemArenas = out.0;
            let ws: &mut PhysicalWorkspace = &mut out.1;

            // Run the request-scoped operation using the workspace's handle_request
            let res = ws.handle_request(|req_ws| match fs_find_in_worktree(arena, req_ws, &glob, &query) {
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

            res
        } else {
            Err("server workspace not initialized".to_string())
        };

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

        // Lock the yoked workspace and use it
        let mut maybe_yoked = self.yoked.lock().unwrap();
        let result = if let Some(yoke) = maybe_yoked.as_mut() {
            let out = yoke.get_mut();
            let arena: &FindRsItemArenas = out.0;
            let ws: &mut PhysicalWorkspace = &mut out.1;

            let res = ws.handle_request(|req_ws| match fs_find_at_ref(arena, req_ws, &params.0.git_ref, &glob, &query) {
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

            res
        } else {
            Err("server workspace not initialized".to_string())
        };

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

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("Starting find-rs-item MCP server...");

    // Create a boxed arena and a yoked tuple (&arena, PhysicalWorkspace) tied to that arena.
    let cart = Box::new(FindRsItemArenas::new());
    let yoke = Yoke::attach_to_cart(cart, |_cart: &Box<FindRsItemArenas>| {
        // The closure builds the yoked output that may borrow from the cart.
        let arena_ref: &FindRsItemArenas = &_cart;
        let ws = PhysicalWorkspace::new(get_repo_root());
        (arena_ref, ws)
    });

    let server = FindServer::new();
    // Store the yoked workspace in the server for use by handlers
    *server.yoked.lock().unwrap() = Some(yoke);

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
