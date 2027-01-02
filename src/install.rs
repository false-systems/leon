//! The desktop installer, in the binary: the entry, the icons and the launcher
//! link, not the executable. The logic lives here rather than in the shell
//! after the shell's launcher replacement could delete an executable that
//! already sat at the launcher path (PR #14, review round 1).
//!
//! `leon install [--prefix PATH] [--bin PATH]` replaces
//! `packaging/install-desktop.sh`, which is now a thin wrapper that only finds
//! the executable and execs this subcommand. `PREFIX` and `LEON_BIN` still
//! apply, and with neither `--bin` nor `LEON_BIN` the running executable
//! installs itself: `current_exe` resolves to the real binary even through a
//! launcher symlink.

use crate::store::Result;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The desktop entry template, embedded so an installed binary needs no
/// checkout beside it.
const DESKTOP_ENTRY: &str = include_str!("../packaging/leon.desktop");
/// The hicolor icon set, embedded for the same reason.
const ICONS: &[(u16, &[u8])] = &[
    (16, include_bytes!("../packaging/icons/leon-16.png")),
    (32, include_bytes!("../packaging/icons/leon-32.png")),
    (48, include_bytes!("../packaging/icons/leon-48.png")),
    (64, include_bytes!("../packaging/icons/leon-64.png")),
    (128, include_bytes!("../packaging/icons/leon-128.png")),
    (256, include_bytes!("../packaging/icons/leon-256.png")),
    (512, include_bytes!("../packaging/icons/leon-512.png")),
];

pub(crate) fn install(args: &[OsString]) -> Result<i32> {
    let mut prefix = std::env::var_os("PREFIX");
    let mut bin = std::env::var_os("LEON_BIN");
    let mut arguments = args.iter();
    while let Some(arg) = arguments.next() {
        match arg.to_str() {
            Some("--prefix") => prefix = arguments.next().cloned(),
            Some("--bin") => bin = arguments.next().cloned(),
            _ => {
                eprintln!(
                    "usage: leon install [--prefix PATH] [--bin PATH] (PREFIX and LEON_BIN also apply)"
                );
                return Ok(2);
            }
        }
    }
    let prefix = match prefix {
        Some(prefix) if !prefix.is_empty() => PathBuf::from(prefix),
        _ => home()?
            .ok_or_else(|| {
                Box::<dyn std::error::Error>::from(
                    "Leon installation prefix unavailable: no home directory and no PREFIX set",
                )
            })?
            .join(".local"),
    };
    install_into(&prefix, bin.as_deref())?;
    Ok(0)
}

/// One install of the desktop entry, icons and launcher link into `prefix`,
/// launching through `bin` (already resolved to a regular executable).
fn install_into(prefix: &Path, bin: Option<&OsStr>) -> Result<()> {
    let executable = executable(bin)?;
    let prefix = canonicalize_path(prefix)?;
    validate_prefix(&prefix)?;
    let launcher = prefix.join("share/leon/leon");
    if std::fs::symlink_metadata(&launcher).is_ok_and(|meta| meta.is_dir()) {
        return Err("Leon launcher path is an existing directory; refusing to replace it".into());
    }
    // The one case the shell got wrong: replacing the launcher when the
    // executable already lives there deletes the executable and leaves a link
    // pointing at itself.
    if executable == launcher {
        return Err(
            "The Leon executable is the launcher path itself: replacing it would delete the executable. Point --bin at the real binary or choose another prefix".into(),
        );
    }
    std::fs::create_dir_all(prefix.join("share/applications"))?;
    std::fs::create_dir_all(prefix.join("share/leon"))?;
    replace_launcher(&launcher, &executable)?;
    write_desktop_entry(&prefix, &launcher)?;
    for (size, bytes) in ICONS {
        let dir = prefix.join(format!("share/icons/hicolor/{size}x{size}/apps"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("leon.png"), bytes)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("leon.png"), std::fs::Permissions::from_mode(0o644))?;
    }
    run_if_present(
        "update-desktop-database",
        &[prefix.join("share/applications").into_os_string()],
    );
    if prefix.join("share/icons/hicolor/index.theme").is_file() {
        run_if_present(
            "gtk-update-icon-cache",
            &[
                OsString::from("-f"),
                OsString::from("-t"),
                prefix.join("share/icons/hicolor").into_os_string(),
            ],
        );
    }
    note_unconfigured_checkouts();
    Ok(())
}

/// Replace `launcher` with a link to `executable`, renaming a same-directory
/// temporary link so a failure leaves the old link untouched.
fn replace_launcher(launcher: &Path, executable: &Path) -> Result<()> {
    let temporary = launcher
        .parent()
        .ok_or("Leon launcher has no parent directory")?
        .join(format!("leon.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    std::os::unix::fs::symlink(executable, &temporary).map_err(|error| {
        format!(
            "Leon temporary launcher creation failed; the existing path was left untouched: {error}"
        )
    })?;
    if let Err(error) = std::fs::rename(&temporary, launcher) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!(
            "Leon launcher replacement failed; the destination was not removed: {error}"
        )
        .into());
    }
    Ok(())
}

fn write_desktop_entry(prefix: &Path, launcher: &Path) -> Result<()> {
    let icon = prefix.join("share/icons/hicolor/256x256/apps/leon.png");
    let entry = desktop_entry(&launcher.to_string_lossy(), &icon.to_string_lossy());
    let desktop = prefix.join("share/applications/leon.desktop");
    std::fs::write(&desktop, entry.as_bytes())?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&desktop, std::fs::Permissions::from_mode(0o644))?;
    Ok(())
}

/// The template with `Exec`, `TryExec` and `Icon` bound to this installation.
fn desktop_entry(launcher: &str, icon: &str) -> String {
    let exec = exec_escape(launcher);
    let try_exec = string_escape(launcher);
    let icon = string_escape(icon);
    let mut entry = String::new();
    for line in DESKTOP_ENTRY.lines() {
        match line {
            "Exec=leon" => entry.push_str(&format!("Exec=\"{exec}\"\n")),
            "TryExec=leon" => entry.push_str(&format!("TryExec={try_exec}\n")),
            "Icon=leon" => entry.push_str(&format!("Icon={icon}\n")),
            _ => {
                entry.push_str(line);
                entry.push('\n');
            }
        }
    }
    entry
}

/// Exec first escapes the field's reserved characters, then the desktop string
/// layer doubles every backslash: `%` doubles, and `\`, `"`, `$` and `` ` ``
/// each gain one backslash before that doubling.
fn exec_escape(path: &str) -> String {
    let escaped = path
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    string_escape(&escaped)
}

/// The desktop string layer alone: every backslash doubles.
fn string_escape(path: &str) -> String {
    path.replace('\\', "\\\\")
}

/// The executable to launch, resolved to a complete regular file.
fn executable(bin: Option<&OsStr>) -> Result<PathBuf> {
    let raw = match bin {
        Some(raw) if !raw.is_empty() => PathBuf::from(raw),
        _ => std::env::current_exe()?,
    };
    validate_control_characters(raw.as_os_str(), "Leon executable path")?;
    let resolved = std::fs::canonicalize(&raw)
        .map_err(|_| "Could not resolve the complete Leon executable path")?;
    let meta = std::fs::symlink_metadata(&resolved)
        .map_err(|_| "Leon executable is not a regular executable file after path resolution")?;
    if !meta.is_file() {
        return Err(
            "Leon executable is not a regular executable file after path resolution".into(),
        );
    }
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(
            "Leon executable is not a regular executable file after path resolution".into(),
        );
    }
    Ok(resolved)
}

/// The prefix as a complete path, resolving what exists and keeping the rest:
/// `realpath -m`, without the sentinel dances the shell needed.
fn canonicalize_path(raw: &Path) -> Result<PathBuf> {
    let absolute = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()?.join(raw)
    };
    let mut existing = absolute.clone();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(parent) = existing.parent().map(Path::to_path_buf) else {
            return Err("Could not resolve the Leon installation prefix".into());
        };
        if parent == existing {
            return Err("Could not resolve the Leon installation prefix".into());
        }
        missing.push(existing.file_name().unwrap().to_os_string());
        existing = parent;
    }
    if !existing.is_dir() {
        return Err(format!("Not a directory: {}", existing.display()).into());
    }
    let mut canonical = std::fs::canonicalize(&existing)?;
    for part in missing.iter().rev() {
        canonical.push(part);
    }
    Ok(canonical)
}

fn validate_prefix(prefix: &Path) -> Result<()> {
    validate_control_characters(prefix.as_os_str(), "Leon installation prefix")?;
    if prefix.as_os_str().to_string_lossy().contains('%') {
        return Err(
            "Leon installation prefix contains %, which this desktop launcher cannot parse; choose a prefix without %".into(),
        );
    }
    Ok(())
}

/// Shell case patterns match embedded newlines and other control bytes, and so
/// does this: the desktop entry is written line by line.
fn validate_control_characters(path: &OsStr, what: &str) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if path
        .as_bytes()
        .iter()
        .any(|&byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(format!("{what} contains unsupported control characters").into());
    }
    Ok(())
}

fn home() -> Result<Option<PathBuf>> {
    Ok(std::env::var_os("HOME").map(PathBuf::from))
}

/// Run a desktop integration helper when this machine has it, as the shell's
/// `command -v` guard did; a missing program is not an error.
fn run_if_present(program: &str, args: &[OsString]) {
    let _ = std::process::Command::new(program).args(args).status();
}

fn note_unconfigured_checkouts() {
    let config_home = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(value) if Path::new(&value).is_absolute() => PathBuf::from(value),
        _ => match home() {
            Ok(Some(home)) => home.join(".config"),
            _ => return,
        },
    };
    if !config_home.join("leon/checkouts.json").is_file() {
        eprintln!(
            "Note: no Leon checkout is configured. Create {}/leon/checkouts.json with a JSON array of checkout paths.",
            config_home.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A throwaway directory per test, as the child-tree tests do it.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leon-install-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn executable_file(path: &Path) {
        std::fs::write(path, b"#!/bin/sh\nexec true\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // PR #14 review round 1, the blocking bug: installing with the executable
    // already at the launcher path must refuse and leave the executable alone,
    // where the shell deleted it and left a link pointing at itself.
    #[test]
    fn refuses_when_the_executable_is_the_launcher_path_and_keeps_it() {
        let root = scratch("self");
        let prefix = root.join("prefix");
        std::fs::create_dir_all(prefix.join("share/leon")).unwrap();
        let launcher = prefix.join("share/leon/leon");
        executable_file(&launcher);
        let before = std::fs::read(&launcher).unwrap();
        let error = install_into(&prefix, Some(launcher.as_os_str()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("launcher path itself"), "{error}");
        assert!(std::fs::symlink_metadata(&launcher).unwrap().is_file());
        assert_eq!(std::fs::read(&launcher).unwrap(), before);
    }

    // A second install replaces the old link, atomically by rename, leaving no
    // temporary behind.
    // The entry, icons and link all land under the prefix.
    #[test]
    fn writes_the_entry_icons_and_link() {
        let root = scratch("full");
        let prefix = root.join("prefix");
        let bin = root.join("bin");
        executable_file(&bin);
        install_into(&prefix, Some(bin.as_os_str())).unwrap();
        // The installer canonicalizes the prefix, so the entry names the
        // complete path (on macOS that resolves /var to /private/var).
        let prefix = std::fs::canonicalize(&prefix).unwrap();
        let launcher = prefix.join("share/leon/leon");
        assert_eq!(
            std::fs::read_link(&launcher).unwrap(),
            std::fs::canonicalize(&bin).unwrap()
        );
        let entry =
            std::fs::read_to_string(prefix.join("share/applications/leon.desktop")).unwrap();
        assert_eq!(
            entry
                .lines()
                .find(|line| line.starts_with("Exec="))
                .unwrap(),
            format!("Exec=\"{}\"", launcher.display())
        );
        assert_eq!(
            entry
                .lines()
                .find(|line| line.starts_with("TryExec="))
                .unwrap(),
            format!("TryExec={}", launcher.display())
        );
        assert_eq!(
            entry
                .lines()
                .find(|line| line.starts_with("Icon="))
                .unwrap(),
            format!(
                "Icon={}",
                prefix
                    .join("share/icons/hicolor/256x256/apps/leon.png")
                    .display()
            )
        );
        for (size, bytes) in ICONS {
            assert_eq!(
                std::fs::read(
                    prefix.join(format!("share/icons/hicolor/{size}x{size}/apps/leon.png"))
                )
                .unwrap()
                .len(),
                bytes.len()
            );
        }
    }

    // A prefix the desktop entry cannot parse is refused before anything is
    // written, control characters included.
    #[test]
    fn refuses_a_prefix_the_entry_cannot_parse() {
        let root = scratch("prefix");
        let bin = root.join("bin");
        executable_file(&bin);
        for bad in ["per%cent", "con\ntrol", "con\u{7f}trol"] {
            let error = install_into(&root.join(bad), Some(bin.as_os_str()));
            assert!(error.is_err(), "{bad}");
        }
        // Nothing was created under the refused prefixes.
        assert!(!root.join("per%cent").join("share").exists());
    }

    // The escaping rules, pinned exactly: Exec doubles `%`, then escapes `\`,
    // `"`, `$` and `` ` ``, then doubles every backslash again; TryExec and
    // Icon take the backslash doubling alone.
    #[test]
    fn desktop_field_escaping_matches_the_shell_rules() {
        assert_eq!(exec_escape("/usr/local/bin/leon"), "/usr/local/bin/leon");
        assert_eq!(exec_escape("/a%b"), "/a%%b");
        assert_eq!(exec_escape("plain"), "plain");
        // One backslash: the Exec layer makes two, the string layer doubles
        // them again.
        assert_eq!(exec_escape(r"/a\b"), format!("/a{}b", "\\".repeat(4)));
        // A quote, a dollar and a backtick each gain one backslash in the Exec
        // layer, kept after the string layer's doubling.
        assert_eq!(
            exec_escape("/a b\"c $d `e`"),
            format!("/a b{e}\"c {e}$d {e}`e{e}`", e = "\\".repeat(2))
        );
        // The string layer alone doubles every backslash.
        assert_eq!(string_escape(r"/a\b"), format!("/a{}b", "\\".repeat(2)));
        let entry = desktop_entry(
            "/opt/leon/share/leon/leon",
            "/opt/leon/share/icons/hicolor/256x256/apps/leon.png",
        );
        assert!(entry.contains("Exec=\"/opt/leon/share/leon/leon\""));
        assert!(entry.contains("TryExec=/opt/leon/share/leon/leon"));
        assert!(entry.contains("Icon=/opt/leon/share/icons/hicolor/256x256/apps/leon.png"));
        assert!(entry.contains("Name=trans LEON express"));
    }
}
