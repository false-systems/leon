use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const DIR: &str = "false-protocol";
const PIN: &str = "false-protocol.contract";
const SOURCE: &str = "false-systems/false-protocol";
// The occurrence envelope definition Leon's inline reader (src/raw.rs)
// follows: the wire fields, the severity and enrichment tokens, the RFC 3339
// time validation and the {id}.json store naming, at the pinned commit.
const FILES: [&str; 4] = [
    "src/occurrence/event.rs",
    "src/occurrence/types.rs",
    "src/occurrence/time.rs",
    "src/occurrence/store.rs",
];

fn require_kind(path: &Path, directory: bool) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if (directory && kind.is_dir()) || (!directory && kind.is_file()) {
        Ok(())
    } else {
        Err(Error::other(format!(
            "unexpected file type: {}",
            path.display()
        )))
    }
}

fn relative(dir: &Path, path: &Path) -> io::Result<String> {
    // Join the path components, never normalizing separators: on Unix a
    // backslash is a literal filename character, so a file named
    // `src\occurrence\event.rs` must not pass as the known
    // src/occurrence/event.rs and be replaced away unread.
    let rest = path
        .strip_prefix(dir)
        .map_err(|e| Error::other(e.to_string()))?;
    let mut name = String::new();
    for component in rest.components() {
        let part = component
            .as_os_str()
            .to_str()
            .ok_or_else(|| Error::other("non-UTF-8 path"))?;
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part);
    }
    Ok(name)
}

// Read only the four known names, never a path supplied by a pin. Refuse
// extra entries, including directories that prefix no known file and any
// non-file non-directory entry, before either verifying or replacing a copy.
fn inventory(dir: &Path) -> io::Result<()> {
    require_kind(dir, true)?;
    let mut stack: Vec<PathBuf> = vec![dir.to_owned()];
    while let Some(current) = stack.pop() {
        for item in fs::read_dir(&current)? {
            let item = item?;
            let path = item.path();
            let kind = item.file_type()?;
            if kind.is_dir() {
                let prefix = format!("{}/", relative(dir, &path)?);
                if !FILES.iter().any(|name| name.starts_with(&prefix)) {
                    return Err(Error::other(format!(
                        "unexpected entry: {}",
                        path.display()
                    )));
                }
                stack.push(path);
            } else if kind.is_file() {
                let name = relative(dir, &path)?;
                if !FILES.iter().any(|known| *known == name) {
                    return Err(Error::other(format!(
                        "unexpected entry: {}",
                        path.display()
                    )));
                }
            } else {
                return Err(Error::other(format!(
                    "unexpected entry: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn header(commit: &str) -> io::Result<String> {
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::other("expected full Git commit id"));
    }
    Ok(format!("source: {SOURCE}\ncommit: {commit}\n"))
}

fn digest(name: &str, data: &[u8]) -> String {
    format!("sha256: {:x} {name}\n", Sha256::digest(data))
}

fn check(vendor: &Path) -> io::Result<()> {
    require_kind(vendor, true)?;
    let dir = vendor.join(DIR);
    inventory(&dir)?;
    let path = vendor.join(PIN);
    require_kind(&path, false)?;
    let pin = fs::read_to_string(path)?;
    let commit = pin
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix("commit: "))
        .ok_or_else(|| Error::other("missing commit in pin"))?;
    let mut expected = header(commit)?;
    for name in FILES {
        expected.push_str(&digest(name, &fs::read(dir.join(name))?));
    }
    if expected != pin {
        return Err(Error::other(
            "contract source, file list or digest mismatch",
        ));
    }
    Ok(())
}

fn git(source: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    // A hook in the consumer may export paths pointing at its own repository.
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_PREFIX")
        .current_dir(source)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(output.stdout)
}

fn stage(source: &Path, revision: &str, stage: &Path) -> io::Result<()> {
    let rev = format!("{revision}^{{commit}}");
    let oid = git(source, &["rev-parse", "--verify", "--end-of-options", &rev])?;
    let commit = String::from_utf8_lossy(&oid);
    let commit = commit.trim();
    let mut pin = header(commit)?;
    fs::create_dir(stage.join(DIR))?;
    for name in FILES {
        let object = format!("{commit}:{name}");
        let bytes = git(source, &["cat-file", "blob", &object])?;
        let target = stage.join(DIR).join(name);
        fs::create_dir_all(
            target
                .parent()
                .ok_or_else(|| Error::other("missing parent"))?,
        )?;
        pin.push_str(&digest(name, &bytes));
        fs::write(target, bytes)?;
    }
    fs::write(stage.join(PIN), pin)?;
    check(stage)
}

fn install(vendor: &Path, stage: &Path) -> io::Result<()> {
    let dir = vendor.join(DIR);
    let pin = vendor.join(PIN);
    let previous = stage.join("previous");
    let staged = stage.join(DIR);
    if fs::symlink_metadata(&pin).is_ok() {
        require_kind(&pin, false)?;
    }
    let replacing = dir.try_exists()?;
    if replacing {
        inventory(&dir)?;
        fs::rename(&dir, &previous)?;
    }
    // Both names are on the same filesystem. Move the pin last, restoring
    // the old directory if either move fails.
    let publish = || {
        fs::rename(&staged, &dir)?;
        if let Err(error) = fs::rename(stage.join(PIN), &pin) {
            fs::rename(&dir, &staged)?;
            return Err(error);
        }
        Ok(())
    };
    if let Err(error) = publish() {
        if replacing {
            fs::rename(&previous, &dir)?;
        }
        return Err(error);
    }
    Ok(())
}

fn refresh(vendor: &Path, source: &Path, revision: &str) -> io::Result<()> {
    fs::create_dir_all(vendor)?;
    require_kind(vendor, true)?;
    // Exclusive creation also keeps two writers from interleaving. Leave
    // any interrupted or failed recovery intact for manual inspection.
    let work = vendor.join(".false-protocol-staging");
    fs::create_dir(&work)?;
    let result = stage(source, revision, &work).and_then(|()| install(vendor, &work));
    if result.is_err() && work.join("previous").try_exists()? {
        return Err(Error::other(format!(
            "restore the saved copy in {}",
            work.display()
        )));
    }
    fs::remove_dir_all(work)?;
    result
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [vendor, flag] if flag == OsStr::new("--check") => check(Path::new(vendor)),
        [vendor, source, revision] if source != OsStr::new("--check") => refresh(
            Path::new(vendor),
            Path::new(source),
            revision
                .to_str()
                .ok_or_else(|| Error::other("invalid revision"))?,
        ),
        _ => Err(Error::other(
            "usage: vendor-false-protocol.sh --check | <false-protocol-checkout> <commit>",
        )),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => {
            println!("false-protocol vendor pin verified");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("false-protocol: {error}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn failed_pin_publish_restores_both_directories() -> io::Result<()> {
    let root = env::temp_dir().join(format!("false-protocol-publish-{}", std::process::id()));
    fs::create_dir(&root)?;
    let stage = root.join("stage");
    fs::create_dir(root.join(DIR))?;
    fs::create_dir_all(stage.join(DIR))?;
    fs::write(root.join(PIN), "old pin")?;
    let file = Path::new(DIR).join("src/occurrence/event.rs");
    fs::create_dir_all(
        root.join(&file)
            .parent()
            .ok_or_else(|| Error::other("parent"))?,
    )?;
    fs::create_dir_all(
        stage
            .join(&file)
            .parent()
            .ok_or_else(|| Error::other("parent"))?,
    )?;
    fs::write(root.join(&file), "old")?;
    fs::write(stage.join(&file), "new")?;

    // Omit the staged pin: the directory swap succeeds, but publishing cannot.
    assert_eq!(
        install(&root, &stage).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(fs::read(root.join(PIN))?, b"old pin");
    assert_eq!(fs::read(root.join(&file))?, b"old");
    assert_eq!(fs::read(stage.join(&file))?, b"new");
    fs::remove_dir_all(root)
}

#[test]
fn replace_refuses_an_unexpected_entry_and_keeps_the_old_copy() -> io::Result<()> {
    let root = env::temp_dir().join(format!("false-protocol-inventory-{}", std::process::id()));
    fs::create_dir(&root)?;
    let stage = root.join("stage");
    let dir = root.join(DIR);
    fs::create_dir_all(dir.join("src/occurrence"))?;
    fs::write(dir.join("src/occurrence/event.rs"), "old")?;
    fs::write(dir.join("unexpected.txt"), "keep me")?;
    fs::write(root.join(PIN), "old pin")?;
    // A complete staged replacement: without the pre-replacement inventory
    // check this install would succeed and replace the old copy, so the
    // assertions below pin that check and not some later failure.
    fs::create_dir_all(stage.join(DIR).join("src/occurrence"))?;
    fs::write(stage.join(DIR).join("src/occurrence/event.rs"), "new")?;
    fs::write(stage.join(PIN), "new pin")?;

    // The pre-replacement inventory refuses the copy with the unexpected
    // entry before anything moves, so nothing is replaced or deleted.
    assert!(install(&root, &stage).is_err());
    assert_eq!(fs::read(dir.join("unexpected.txt"))?, b"keep me");
    assert_eq!(fs::read(dir.join("src/occurrence/event.rs"))?, b"old");
    assert_eq!(fs::read(root.join(PIN))?, b"old pin");
    fs::remove_dir_all(root)
}

#[cfg(unix)]
#[test]
fn inventory_refuses_a_backslash_name_that_would_normalize_to_a_known_file() -> io::Result<()> {
    let root = env::temp_dir().join(format!("false-protocol-backslash-{}", std::process::id()));
    let dir = root.join(DIR);
    fs::create_dir_all(&dir)?;
    // On Unix a backslash is a literal filename character, not a separator.
    fs::write(dir.join("src\\occurrence\\event.rs"), "odd")?;
    assert!(inventory(&dir).is_err());
    fs::remove_dir_all(root)
}
