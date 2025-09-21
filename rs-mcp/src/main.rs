//! MCP server exposing JSON-only find tools for Rust projects.
//! Tools: `find_in_worktree`, `find_at_ref`, and `get_info`.

use rmcp::{
    Json, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::Parameters},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use find_rs_item::json_types as jr;
use find_rs_item::{
    FindRsItemArenas, Query, fs_provider::FsProvider, fs_providers::PhysicalFs,
    workspace_cached::Workspace,
};
extern crate stats_alloc;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::path::PathBuf;
use tokio::sync::oneshot;

const REPO_ROOT_ENV_VAR: &str = "RS_MCP_REPO_ROOT";
const DEFAULT_PATTERN_STR: &str = "**/*.rs";
const ACTOR_MESSAGE_BUFFER_SIZE: usize = 16;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindRequest {
    pub pattern: Option<String>,
    pub query: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindAtRefRequest {
    pub git_ref: String,
    pub pattern: Option<String>,
    pub query: String,
}

pub enum ActorRequest {
    FindJsonInWorktree {
        pattern: String,
        query: String,
        resp: oneshot::Sender<Result<jr::SearchResultsResponse, String>>,
    },
    FindJsonAtRef {
        git_ref: String,
        pattern: String,
        query: String,
        resp: oneshot::Sender<Result<jr::SearchResultsResponse, String>>,
    },
}

pub struct FindServer {
    tool_router: ToolRouter<Self>,
    actor_tx: tokio::sync::mpsc::Sender<ActorRequest>,
}

#[tool_handler(router = self.tool_router)]
impl rmcp::ServerHandler for FindServer {}

#[tool_router(router = tool_router)]
impl FindServer {
    pub fn new(actor_tx: tokio::sync::mpsc::Sender<ActorRequest>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            actor_tx,
        }
    }

    #[tool(
        name = "find_in_worktree",
        description = "Find Rust items in current worktree (JSON)"
    )]
    pub async fn find_in_worktree(
        &self,
        params: Parameters<FindRequest>,
    ) -> Result<Json<jr::SearchResultsResponse>, String> {
        let pattern_str = params
            .0
            .pattern
            .clone()
            .unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
        let (resp_tx, resp_rx) = oneshot::channel();
        let req = ActorRequest::FindJsonInWorktree {
            pattern: pattern_str,
            query: params.0.query.clone(),
            resp: resp_tx,
        };
        self.actor_tx
            .send(req)
            .await
            .map_err(|e| format!("actor send error: {}", e))?;
        let result = resp_rx
            .await
            .map_err(|_| "actor response cancelled".to_string())?;
        result.map(Json)
    }

    #[tool(
        name = "find_at_ref",
        description = "Find Rust items at specific git ref (JSON)"
    )]
    pub async fn find_at_ref(
        &self,
        params: Parameters<FindAtRefRequest>,
    ) -> Result<Json<jr::SearchResultsResponse>, String> {
        let pattern_str = params
            .0
            .pattern
            .clone()
            .unwrap_or_else(|| DEFAULT_PATTERN_STR.to_string());
        let (resp_tx, resp_rx) = oneshot::channel();
        let req = ActorRequest::FindJsonAtRef {
            git_ref: params.0.git_ref.clone(),
            pattern: pattern_str,
            query: params.0.query.clone(),
            resp: resp_tx,
        };
        self.actor_tx
            .send(req)
            .await
            .map_err(|e| format!("actor send error: {}", e))?;
        let result = resp_rx
            .await
            .map_err(|_| "actor response cancelled".to_string())?;
        result.map(Json)
    }

    #[tool(name = "get_info", description = "Get server info")]
    pub async fn get_info(&self) -> String {
        "find-rs-item MCP server".to_string()
    }
}

fn get_repo_root() -> PathBuf {
    if let Ok(repo_root) = std::env::var(REPO_ROOT_ENV_VAR) {
        PathBuf::from(repo_root)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

fn actor_loop(mut rx: tokio::sync::mpsc::Receiver<ActorRequest>) {
    const ENV_MEMORY_LIMIT_MB: &str = "FIND_RS_ITEM_MEMORY_LIMIT_MB";
    let mem_limit = std::env::var(ENV_MEMORY_LIMIT_MB)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(|mb| mb.saturating_mul(1024 * 1024));
    let region = Region::new(&INSTRUMENTED_SYSTEM);
    let mut last_log = std::time::Instant::now();

    loop {
        let workspace = Workspace::new(PhysicalFs::new(get_repo_root()));
        let arena_box = Box::new(FindRsItemArenas::new());

        loop {
            if last_log.elapsed() >= std::time::Duration::from_secs(5) {
                let stats = region.change();
                eprintln!(
                    "alloc stats: allocations={} deallocations={} reallocations={} bytes_allocated={} bytes_deallocated={} bytes_reallocated={}",
                    stats.allocations,
                    stats.deallocations,
                    stats.reallocations,
                    stats.bytes_allocated,
                    stats.bytes_deallocated,
                    stats.bytes_reallocated
                );
                last_log = std::time::Instant::now();

                if let Some(limit) = mem_limit {
                    let pressure: i128 = (stats.bytes_allocated as i128)
                        .saturating_add(stats.bytes_reallocated as i128)
                        .saturating_sub(stats.bytes_deallocated as i128);
                    let limit_i128: i128 = if limit as u128 > (i128::MAX as u128) {
                        i128::MAX
                    } else {
                        limit as i128
                    };
                    if pressure > limit_i128 {
                        eprintln!(
                            "allocator memory pressure exceeded (pressure={} > {}), clearing caches and recreating arena",
                            pressure, limit
                        );
                        break;
                    }
                }
            }

            let msg = match rx.blocking_recv() {
                Some(m) => m,
                None => return,
            };
            match msg {
                ActorRequest::FindJsonInWorktree {
                    pattern,
                    query,
                    resp,
                } => {
                    let arena_ref: &FindRsItemArenas = &arena_box;
                    let res = build_json_in_worktree(arena_ref, &workspace, &pattern, &query);
                    let _ = resp.send(res);
                }
                ActorRequest::FindJsonAtRef {
                    git_ref,
                    pattern,
                    query,
                    resp,
                } => {
                    let arena_ref: &FindRsItemArenas = &arena_box;
                    let res = build_json_at_ref(arena_ref, &workspace, &git_ref, &pattern, &query);
                    let _ = resp.send(res);
                }
            }
        }
    }
}

fn build_json_in_worktree<'repo: 'request, 'request, Fsp: FsProvider<'repo>>(
    arena: &'request FindRsItemArenas,
    workspace: &'repo Workspace<'repo, Fsp>,
    pattern: &str,
    query_str: &str,
) -> Result<jr::SearchResultsResponse, String> {
    let glob = glob::Pattern::new(pattern).map_err(|e| format!("bad pattern: {}", e))?;
    let q = Query::new(query_str).map_err(|e| format!("bad query: {}", e))?;
    let fs_results = find_rs_item::fs::fs_find_in_worktree(arena, workspace, &glob, &q)
        .map_err(|e| format!("{}", e))?;
    Ok(to_response(query_str, fs_results))
}

fn build_json_at_ref<'repo: 'request, 'request: 'repo, Fsp: FsProvider<'repo>>(
    arena: &'request FindRsItemArenas,
    workspace: &'repo Workspace<'repo, Fsp>,
    git_ref: &str,
    pattern: &str,
    query_str: &str,
) -> Result<jr::SearchResultsResponse, String> {
    let glob = glob::Pattern::new(pattern).map_err(|e| format!("bad pattern: {}", e))?;
    let q = Query::new(query_str).map_err(|e| format!("bad query: {}", e))?;
    let fs_results = find_rs_item::fs::fs_find_at_ref(arena, workspace, git_ref, &glob, &q)
        .map_err(|e| format!("{}", e))?;
    Ok(to_response(query_str, fs_results))
}

fn to_response<'a>(
    query: &str,
    fs_results: Vec<find_rs_item::fs::FsSearchResult<'a>>,
) -> jr::SearchResultsResponse {
    let mut out: Vec<jr::SearchResultJson> = Vec::new();
    for fr in fs_results {
        for r in fr.results {
            out.push(r.to_json(&fr.file));
        }
    }
    jr::SearchResultsResponse {
        query: query.to_string(),
        results: out,
        errors: None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("Starting find-rs-item MCP server...");
    let (tx, rx) = tokio::sync::mpsc::channel::<ActorRequest>(ACTOR_MESSAGE_BUFFER_SIZE);
    std::thread::spawn(move || actor_loop(rx));

    let server = FindServer::new(tx);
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
