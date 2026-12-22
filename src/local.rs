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
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    cmd
}
