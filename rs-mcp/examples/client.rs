use rmcp::ServiceExt;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::model::CallToolRequestParam;
use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Spawn the local server binary (assumes you've built the rs-mcp server)
    let server_path = std::env::var("RS_MCP_SERVER").unwrap_or_else(|_| {
        // default to workspace debug binary
        std::env::current_dir()
            .ok()
            .and_then(|d| {
                d.join("target").join("debug").join("rs-mcp").canonicalize().ok()
            })
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "rs-mcp".to_string())
    });

    // tokio::process::Command is needed by TokioChildProcess::new.
    // Pass the command by value (TokioChildProcess::new accepts Into<TokioCommandWrap>).
    let tokio_cmd = tokio::process::Command::new(server_path);
    let child_transport = TokioChildProcess::new(tokio_cmd)?;

    // Create the client attached to the server's stdio
    let client = ().serve(child_transport).await?;

    // List available tools
    let tools = client.peer().list_tools(Default::default()).await?;
    println!("tools: {:?}", tools);

    // Prepare parameters matching the server's `FindRequest` and call via `call_tool`.
    let params_value = json!({
        "pattern": "**/*.rs",
        "query": "main"
    });

    let call_params = CallToolRequestParam {
        name: "find_in_worktree".into(),
        arguments: params_value.as_object().cloned(),
    };

    // Call the tool and print the JSON result
    let resp = client.peer().call_tool(call_params).await?;
    println!("find_in_worktree result: {:#?}", resp);

    Ok(())
}
