use std::path::{Path, PathBuf};
use std::process::Command;

// Finder does not normally inherit the shell's tool directories.
pub fn local(name: &str, path: &Path) -> Command {
    let installed = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && name != "git")
        .and_then(|home| {
            [".cargo/bin", ".local/bin"]
                .into_iter()
                .map(|dir| home.join(dir).join(name))
                .find(|p| p.is_file())
        });
    let mut cmd = Command::new(installed.unwrap_or_else(|| name.into()));
    cmd.current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        // Equivalent to --no-lazy-fetch on Git versions that support it.
        // Git 2.43 rejects the flag; deny every transport there as well.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    cmd
}

pub fn git_dir(path: &Path) -> Option<PathBuf> {
    let out = local("git", path)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\n')?);
    if !path.is_absolute() || !std::fs::symlink_metadata(&path).ok()?.is_dir() {
        return None;
    }
    path.canonicalize().ok()
}
