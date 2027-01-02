mod brief;
mod child;
mod commit_status;
mod context;
mod event;
mod fonts;
mod install;
mod linux;
mod local;
mod pr_status;
mod raw;
mod refresh;
mod store;
#[cfg(test)]
mod tests;
mod ui;
use std::path::PathBuf;
use store::{Result, Snapshot, Sources};

fn run() -> Result<i32> {
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|arg| arg == "install") {
        return install::install(&arguments[1..]);
    }
    let mut paths = Vec::new();
    let mut check = false;
    for arg in arguments {
        if arg == "--check" {
            check = true;
        } else if arg == "--help" || arg == "-h" {
            println!(
                "Usage: leon [--check] [CHECKOUT ...]\nInspect retained local events. --check prints counts without opening a window.\nExit codes: 0 read, 1 failed, 2 usage, 4 partial.\nOr: leon install [--prefix PATH] [--bin PATH] installs the desktop entry, icons and launcher."
            );
            return Ok(0);
        } else if arg.to_string_lossy().starts_with('-') {
            eprintln!("leon: unknown option; try --help");
            return Ok(2);
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    #[cfg(target_os = "linux")]
    if !check && gpui::guess_compositor() == "Headless" {
        return Err(
            "Open Leon in a Wayland or X11 desktop, or use leon --check without a display.".into(),
        );
    }
    let (dir, settings) = store::private_dirs()?;
    let mut workspace: Option<PathBuf> = None;
    if paths.is_empty() {
        // Settings are optional and read-only; only state needs a writable directory.
        match std::fs::symlink_metadata(&settings) {
            Ok(meta) if !meta.is_dir() => return Err("Expected Leon settings directory".into()),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
        if !check {
            match std::fs::read(settings.join("workspace.json")) {
                Ok(bytes) => workspace = Some(serde_json::from_slice(&bytes)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        let config = settings.join("checkouts.json");
        match std::fs::read(config) {
            Ok(bytes) => paths = serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                paths.push(std::env::current_dir()?)
            }
            Err(e) => return Err(e.into()),
        }
    }
    let ohjaa = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(
            PathBuf::from(std::env::var_os("HOME").ok_or("HOME unavailable")?).join(".config"),
        )
        .join("ohjaa");
    let sources = Sources::new(paths, ohjaa);
    let mut db = store::open(&dir)?;
    let mut snapshot = sources.read();
    store::sync(&mut db, &mut snapshot)?;
    if check {
        return Ok(report(&snapshot));
    }
    ui::open(snapshot, sources, db, workspace);
    Ok(0)
}

fn report(data: &Snapshot) -> i32 {
    let warnings = data.warnings(None);
    for msg in &warnings {
        eprintln!("leon: {msg}");
    }
    for name in &data.repos {
        let events: Vec<_> = data.events.iter().filter(|e| e.repo == *name).collect();
        if data.partial_links(name, None) {
            println!("{name}: {}", partial_counts(events.len()));
            continue;
        }
        let mut causal = 0;
        let mut shared = 0;
        for (i, e) in events.iter().enumerate() {
            for b in &events[..i] {
                match event::link(e, b, &data.events, true) {
                    Some(event::Link::Shared(_)) => shared += 1,
                    Some(_) => causal += 1,
                    None => (),
                }
            }
        }
        println!(
            "{name}: {} retained · {causal} causal · {shared} shared",
            events.len()
        );
    }
    let mut threads = std::collections::BTreeMap::<_, std::collections::BTreeSet<_>>::new();
    for e in data.events.iter().filter(|e| !e.work.is_empty()) {
        threads.entry(&e.work).or_default().insert(&e.repo);
    }
    for (id, repos) in threads {
        println!("{id}: observed in {} stores", repos.len());
    }
    if warnings.is_empty() {
        0
    } else {
        eprintln!("leon: partial coverage");
        4
    }
}

fn partial_counts(n: usize) -> String {
    if n == 0 {
        "partial · event and connection counts unknown".into()
    } else {
        format!("partial · at least {n} retained · connection counts unknown")
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("leon: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
