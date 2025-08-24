use find_rs_item::{fs::{fs_find_in_worktree, fs_find_at_ref}, physicalfs::PhysicalWorkspace, Query};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    
    println!("Testing PhysicalWorkspace with find-rs-item crate...\n");
    
    // Create search pattern for all source files
    let search_pattern = glob::Pattern::new("src/**/*.rs")?;
    
    // Create a workspace
    let mut workspace = PhysicalWorkspace::new(repo_root);
    
    // Test 1: Find a function in the current worktree
    println!("1. Finding 'find' function in worktree:");
    let query = Query::new("find")?;
    let arena = find_rs_item::FindRsItemArenas::new();
    let results = workspace.handle_request(|workspace| {
        fs_find_in_worktree(&arena, workspace, &search_pattern, &query)
    });
    match results {
        Ok(results) => {
            for result in results {
                println!("  {}", result);
            }
        }
        Err(e) => println!("  Error: {:?}", e),
    }
    println!();

    // Test 2: Find a struct
    println!("2. Finding 'PhysicalWorkspace' struct:");
    let query = Query::new("PhysicalWorkspace")?;
    let arena = find_rs_item::FindRsItemArenas::new();
    let results = workspace.handle_request(|workspace| {
        fs_find_in_worktree(&arena, workspace, &search_pattern, &query)
    });
    match results {
        Ok(results) => {
            for result in results {
                println!("  {}", result);
            }
        }
        Err(e) => println!("  Error: {:?}", e),
    }
    println!();

    // Test 3: Find with module prefix
    println!("3. Finding 'physicalfs::PhysicalWorkspace':");
    let query = Query::new("physicalfs::PhysicalWorkspace")?;
    let arena = find_rs_item::FindRsItemArenas::new();
    let results = workspace.handle_request(|workspace| {
        fs_find_in_worktree(&arena, workspace, &search_pattern, &query)
    });
    match results {
        Ok(results) => {
            for result in results {
                println!("  {}", result);
            }
        }
        Err(e) => println!("  Error: {:?}", e),
    }
    println!();

    // Test 4: Find at a specific git ref (HEAD)
    println!("4. Finding 'find' function at HEAD:");
    let query = Query::new("find")?;
    let arena = find_rs_item::FindRsItemArenas::new();
    let results = workspace.handle_request(|workspace| {
        fs_find_at_ref(&arena, workspace, "HEAD", &search_pattern, &query)
    });
    match results {
        Ok(results) => {
            for result in results {
                println!("  {}", result);
            }
        }
        Err(e) => println!("  Error: {:?}", e),
    }
    
    Ok(())
}
