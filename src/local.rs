use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// Run `cmd` bounded (LEON-PROC, values ratified 2026-12-28): 10 s and
/// 1 MiB per stream, and on timeout or over-cap the child is killed,
/// reaped and the failure said. Callers degrade the display on the Err,
/// exactly as they already do for a spawn failure.
pub fn run(cmd: &mut Command) -> Result<std::process::Output, String> {
    let who = cmd.get_program().to_string_lossy().into_owned();
    crate::child::output_bounded(cmd, &who)
}

/// Run `cmd` no later than a deadline shared by related reads. The offline
/// reporter shares this module but has no PR-status caller.
#[allow(dead_code)]
pub fn run_until(cmd: &mut Command, deadline: Instant) -> Result<std::process::Output, String> {
    let who = cmd.get_program().to_string_lossy().into_owned();
    crate::child::output_bounded_until(cmd, &who, deadline)
}

/// [`Command::output`] bounded: the same call, routed through [`run`].
/// Production readers of external tools use this; test fixtures keep the
/// unbounded [`Command::output`].
pub trait BoundedOutput {
    fn output_bounded(&mut self) -> Result<std::process::Output, String>;
    #[allow(dead_code)]
    fn output_bounded_until(&mut self, deadline: Instant) -> Result<std::process::Output, String>;
}

impl BoundedOutput for Command {
    fn output_bounded(&mut self) -> Result<std::process::Output, String> {
        run(self)
    }

    fn output_bounded_until(&mut self, deadline: Instant) -> Result<std::process::Output, String> {
        run_until(self, deadline)
    }
}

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
        .output_bounded()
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
