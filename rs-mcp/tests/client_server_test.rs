use expect_test::expect;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParam;
use rmcp::transport::child_process::TokioChildProcess;
use std::fs;
use std::io::Write;
use std::process::Command;
use tempfile::TempDir;

// Contract: spawn server binary as child, connect via rmcp client, list tools, call get_info and one tool.
// Success: responses are non-empty and stable enough to check with expect-test.
fn init_git_repo_with_history() -> (TempDir, String, String) {
    let td = TempDir::new().expect("tempdir");

    // Create src/lib.rs with initial content (Commit A)
    let src_dir = td.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();
    let file_path = src_dir.join("lib.rs");
    {
        let mut f = fs::File::create(&file_path).unwrap();
        writeln!(f, "pub fn alpha() {{}} // only in commit A").unwrap();
    }

    // Initialize git repo and configure identity
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(td.path())
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {:?} failed", args);
    };
    run(&["init"]);
    run(&["config", "user.name", "tester"]);
    run(&["config", "user.email", "tester@example.com"]);
    run(&["add", "."]);
    run(&["commit", "-m", "commit A"]);

    // Get commit A hash
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(td.path())
        .output()
        .expect("rev-parse");
    assert!(output.status.success());
    let commit_a = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // Modify file and commit again (Commit B)
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&file_path)
            .unwrap();
        writeln!(f, "pub fn beta() {{}} // added in commit B").unwrap();
    }
    run(&["add", "."]);
    run(&["commit", "-m", "commit B"]);

    // Uncommitted change in worktree
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&file_path)
            .unwrap();
        writeln!(f, "pub fn gamma_uncommitted() {{}} // uncommitted").unwrap();
    }

    (td, commit_a, file_path.to_string_lossy().to_string())
}

#[tokio::test(flavor = "current_thread")]
async fn client_server_mock_repo() -> Result<(), Box<dyn std::error::Error>> {
    // Prepare mock git repo
    let (temp_repo, commit_a, _file_path) = init_git_repo_with_history();

    // Ensure server binary is built so path resolution below succeeds
    let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let mut cmd = tokio::process::Command::new("cargo");
    cmd.args(["llvm-cov", "run", "--bin", "rs-mcp", "--no-report"]);
    cmd.current_dir(&workspace_root);
    cmd.env("RS_MCP_REPO_ROOT", temp_repo.path());
    // assert!(build_status.success(), "cargo run server failed");

    // // Determine server binary path; first try Cargo-provided env var for this bin
    // let server_path = std::env::var("CARGO_BIN_EXE_rs-mcp")
    //       .or_else(|_| std::env::var("RS_MCP_SERVER"))
    //       .unwrap_or_else(|_| {
    //     // compute from crate manifest dir: <crate>/../target/debug/rs-mcp
    //     let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    //     let fallback = manifest_dir
    //       .parent()
    //       .unwrap_or(&manifest_dir)
    //       .join("target").join("debug").join("rs-mcp");
    //     fallback.to_string_lossy().to_string()
    //   });

    // // Help diagnose path issues
    // assert!(std::path::Path::new(&server_path).exists(), "server binary not found at {}", server_path);

    // Point server to the mock repo root by setting current_dir
    // let mut cmd = tokio::process::Command::new(server_path);
    // cmd.current_dir(temp_repo.path());

    // Enable coverage collection for the child process
    let cov_dir = workspace_root.join("target").join("llvm-cov-target");
    fs::create_dir_all(&cov_dir)?;
    let prof_path = cov_dir.join("rs-mcp-integration-%p.profraw");
    cmd.env("LLVM_PROFILE_FILE", prof_path.to_str().unwrap());

    let child_transport = TokioChildProcess::new(cmd)?;

    // Connect a client over the child process stdio
    let client = ().serve(child_transport).await?;

    // List tools and assert contains expected names
    let tools = client.peer().list_tools(Default::default()).await?;
    let mut names: Vec<String> = tools
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    let got = format!("{:?}", names);
    expect![[r#"["find_at_ref", "find_in_worktree", "get_info"]"#]].assert_eq(&got);

    // Call get_info (simple string output)
    let info = client
        .peer()
        .call_tool(CallToolRequestParam {
            name: "get_info".into(),
            arguments: None,
        })
        .await?;
    let info_pretty = serde_json::to_string_pretty(&info).unwrap();
    expect![[r#"
{
  "content": [
    {
      "type": "text",
      "text": "find-rs-item MCP server"
    }
  ],
  "isError": false
}
"#]]
    .assert_eq(&format!("{}\n", info_pretty));

    // Test find_at_ref for symbol only in commit A
    let far = client
        .peer()
        .call_tool(CallToolRequestParam {
            name: "find_at_ref".into(),
            arguments: Some(
                serde_json::json!({
                  "git_ref": commit_a,
                  "pattern": "**/*.rs",
                  "query": "alpha",
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        })
        .await?;
    let far_str = serde_json::to_string_pretty(&far).unwrap();
    let far_summary = format!(
        "has_query={} has_results={}",
        far_str.contains("\"query\": \"alpha\""),
        far_str.contains("\"results\":")
    );
    expect![[r#"has_query=true has_results=true"#]].assert_eq(&far_summary);

    // Test find_in_worktree for uncommitted function gamma_uncommitted
    let fiw = client
        .peer()
        .call_tool(CallToolRequestParam {
            name: "find_in_worktree".into(),
            arguments: Some(
                serde_json::json!({
                  "pattern": "**/*.rs",
                  "query": "gamma_uncommitted",
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        })
        .await?;
    let fiw_str = serde_json::to_string_pretty(&fiw).unwrap();
    let fiw_summary = format!(
        "has_query={} has_results={}",
        fiw_str.contains("\"query\": \"gamma_uncommitted\""),
        fiw_str.contains("\"results\":")
    );
    expect![[r#"has_query=true has_results=true"#]].assert_eq(&fiw_summary);

    // Shape checks are covered by the assertions above

    Ok(())
}
