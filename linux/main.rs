//! Build on the laptop, without the desktop dependencies.
#[path = "../src/brief.rs"]
mod brief;
#[path = "../src/child.rs"]
mod child;
#[path = "../src/commit_status.rs"]
mod commit_status;
#[path = "../src/pr_status.rs"]
mod pr_status;
#[path = "../src/local.rs"]
mod local;
#[path = "../src/raw.rs"]
mod raw;

use brief::Brief;
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

fn export() -> Result<u8, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let output = args
        .next()
        .ok_or("Usage: leon-report OUTPUT.json CHECKOUT ...")?;
    if output == "--help" || output == "-h" {
        println!(
            "Usage: leon-report OUTPUT.json CHECKOUT ...\nWrites a new private report. Exit 4 means partial coverage."
        );
        return Ok(0);
    }
    let mut paths = Vec::new();
    let mut clones = std::collections::HashSet::new();
    for arg in args {
        let path = PathBuf::from(arg).canonicalize()?;
        let common = local::git_dir(&path)
            .ok_or_else(|| format!("Not a readable Git checkout: {}", path.display()))?;
        if !clones.insert(common) {
            return Err(format!(
                "Select just one worktree of the same Git clone: {}",
                path.display()
            )
            .into());
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Invalid checkout name")?
            .to_owned();
        if paths.iter().any(|(other, _)| other == &name) {
            return Err(format!("Duplicate checkout name: {name}").into());
        }
        paths.push((name, path));
    }
    if paths.is_empty() {
        return Err("Specify at least one Git checkout".into());
    }
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")?;
    let mut b = Brief::read(&paths);
    let mut events = vec![];
    for (name, path) in &paths {
        if let Some(root) = local::git_dir(path) {
            raw::scan(&mut events, &mut b.warnings, name, &root, false);
        } else {
            b.warnings.push(format!("{name}: event store unavailable"));
        }
    }
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    {
        raw::scan(
            &mut events,
            &mut b.warnings,
            "Ohjaa home",
            &config.join("ohjaa"),
            true,
        );
    } else {
        b.warnings.push("Ohjaa home unavailable".into());
    }
    let work:Vec<_>=events.iter().filter(|e|!e.work.is_empty()).map(|e|
        json!({"work":e.work,"repo":e.repo,"at":e.at.to_rfc3339(),"kind":e.kind,"status":e.status,"commit":e.commit,"tree":e.tree})).collect();
    let repos: Vec<_> = b
        .repos
        .iter()
        .map(|r| {
            let changes: Vec<_> = r.changes.iter().map(|c| {
            json!({"subject": c.subject, "stamp": c.stamp, "id": c.id, "merged_tip": c.merged_tip})
        }).collect();
            json!({"name":r.name, "branch":r.branch, "proof":r.proof,
            "status_known":r.status_known, "changes":changes})
        })
        .collect();
    let bytes = serde_json::to_vec_pretty(&json!({
        "schema":"leon-linux.v1", "host":host.trim(), "stamp":b.stamp, "repos":repos, "work":work,
        "decisions":b.decisions, "blocked":b.blocked, "other":b.other, "warnings":b.warnings
    }))?;
    if bytes.len() > 1024 * 1024 {
        return Err("Report exceeds 1 MiB. Select fewer checkouts.".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    for warning in &b.warnings {
        eprintln!("{warning}");
    }
    Ok(if b.warnings.is_empty() { 0 } else { 4 })
}

fn main() -> ExitCode {
    match export() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("leon-report: {e}");
            ExitCode::FAILURE
        }
    }
}
