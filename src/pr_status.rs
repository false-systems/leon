//! The `sykli status --pr N --json` read (WP-13, leon#11; contract
//! `sykli-status-pr.v1` — producer spec + golden fixture on sykli main,
//! copied byte-identical to `fixtures/` with a provenance note).
//!
//! The cockpit shows where the current branch's open pull request stands
//! toward landing. Two bounded reads compose it:
//!
//! - ONE `gh pr list` read detects the open PR of the current branch,
//!   scoped to the clone's own GitHub remote;
//! - ONE `sykli status --pr N --json --remote NAME` read composes the
//!   review, gate and CI states from the producer's document.
//!
//! Fail-closed vocabulary (absent ≠ empty ≠ unreadable ≠ unknown):
//! - no GitHub remote in the clone's config, an OBSERVED detached HEAD
//!   (git says HEAD is not a symbolic ref), or an empty answer (no open
//!   PR for the branch): silent absence — no line renders;
//! - a read that fails, times out or answers unreadably — git, `gh` or
//!   sykli — is said as unknown, never assumed absent: one line
//!   `PR state: unknown (…)` where detection failed, unknown states
//!   where the record did not validate;
//! - the checkout moved between the history capture and this read (the
//!   row displays another branch than the one observed): said unknown
//!   with "refresh again", never a verdict for a branch the row does
//!   not display;
//! - `sykli status --pr` unreadable, failed, or not validating as
//!   `sykli-status-pr.v1`: every state reads unknown, never a verdict — a
//!   verdict, including `fine`, is displayed only from a record that
//!   parsed and validated (spec rule 1: a parse failure is unreadable,
//!   never fine).
//!
//! The remote scope is resolved from the clone's config FILES (the common
//! config, the worktree's own config, then `config.worktree` where
//! `extensions.worktreeConfig` is set) — no git process reads the values,
//! and raw urls and configured remote values are never echoed into
//! diagnostics: they can carry embedded credentials. The pattern is
//! ported from the toimija consumer (`toimija src/pr.rs` on main:
//! credential guard, fork filtering, config-file remote resolution); this
//! parser is a deliberately strict subset of git's config syntax — any
//! form it does not understand inside a scope-deciding section makes the
//! scope unverifiable, said as unknown WITHOUT asking `gh` (see
//! `fixtures/sykli-status-pr.v1.fixture.PROVENANCE.md`).
//!
//! Every subprocess rides the same bounded runner as every other external
//! read (10 s / 1 MiB per stream, kill + reap + said — LEON-PROC,
//! `src/child.rs` through `src/local.rs`). Related checkout subprocesses share
//! one absolute Express-refresh deadline: queued work does not start after it
//! and late results say unknown. Local config reads accept only regular files,
//! cap each at 1 MiB, and check that deadline before and after reading; this
//! does not claim to interrupt a kernel-stalled regular-file read.
//! Projection-only: the read
//! writes nothing, fetches nothing, posts nothing. The lines are composed
//! at the on-demand Express refresh (`src/ui/briefing.rs`) — NOT inside
//! `Brief::read()`, which the offline Linux reporter also runs and which
//! must make no network read — and render on the repo's own row (the
//! Express leg detail and the checkouts lane); the read never touches the
//! branch-status proof, which stays the proof source.

use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;

use crate::local::{BoundedOutput, local};

/// The `sykli-status-pr.v1` schema this consumer reads.
const SYKLI_PR_SCHEMA: &str = "sykli-status-pr.v1";
pub(crate) const SHARED_DEADLINE_REASON: &str = "PR status refresh exceeded its shared deadline";
/// Local config files are bounded independently of subprocess output caps.
const CONFIG_READ_CAP: usize = 1 << 20;

/// The PR context of the branch checked out at one checkout. `None` (what
/// [`read`] returns) is the silent absence: no GitHub remote, a detached
/// HEAD, or no open PR for the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrContext {
    /// An open PR was found; its status is composed below.
    Open(PrStatus),
    /// `gh` could not be asked or did not answer readably. Said, never
    /// fabricated: the block renders one line, `PR state: unknown (…)`.
    Unknown(String),
}

/// An open PR for the branch, with what sykli says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrStatus {
    pub number: u64,
    /// The PR's head branch, as `gh` names it; empty where `gh` did not say.
    pub branch: String,
    pub title: String,
    /// The PR's state as `gh` reported it (`open`; the read filters on it).
    pub state: String,
    /// What sykli says of the PR, or why it could not be asked.
    pub status: StatusRead,
}

/// What `sykli status --pr N --json` said, or why it said nothing readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusRead {
    /// A `sykli-status-pr.v1` record that parsed and validated.
    Read(PrRecord),
    /// sykli could not be asked, failed, or answered unreadably: every
    /// state is unknown, never a verdict.
    Unknown(String),
}

/// A validated `sykli-status-pr.v1` record. A word outside the contract's
/// set reads as `unknown` for that part, never as a verdict; a count that
/// is not a number is not displayed, never read as zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRecord {
    /// The PR head commit the record answers for; rendered short beside the
    /// review so the reader sees what the verdict applies to.
    pub head: Option<String>,
    pub review: ReviewRecord,
    pub gate: GateState,
    pub ci: CiState,
    /// Always present in a valid record, empty included: a confirmed
    /// "nothing missing" stays distinguishable from an incomplete record.
    pub missing: Vec<String>,
}

/// The review part of the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRecord {
    pub state: ReviewState,
    /// Displayed only where the state is `fresh`: a level beside any other
    /// state says nothing of the PR as it stands.
    pub level: Option<Level>,
    pub blocking: Option<u64>,
    pub look: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewState {
    Fresh,
    Stale,
    Unreviewed,
    Unreadable,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Fine,
    Look,
    Blocking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    Proven,
    Unproven,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    Green,
    Failing,
    Pending,
    Unknown,
}

/// What the row displays, captured when Brief::read collected the
/// checkout's history: the confirmed branch, or — where the branch
/// report could not confirm one — the displayed tip's OID. The PR pass
/// re-reads the checkout afterwards, so a switch during the refresh
/// could otherwise attach another branch's verdict to the displayed
/// tip; where the checkout no longer matches, the lines say unknown
/// (the same "refresh again" vocabulary brief.rs uses for this race).
#[derive(Debug, Clone, Copy, Default)]
pub struct Displayed<'a> {
    pub branch: Option<&'a str>,
    pub head: Option<&'a str>,
}

/// The PR context of the branch checked out at `path`, or `None` where
/// there is nothing to ask about. Every read shares `deadline`.
fn read_until(path: &Path, displayed: Displayed<'_>, deadline: Instant) -> Option<PrContext> {
    read_with_until(
        path,
        &mut local("gh", path),
        &mut local("sykli", path),
        displayed,
        Some(deadline),
    )
}

/// The cockpit's PR lines for one checkout. Child subprocesses share the
/// absolute deadline and late results are rejected. Local config reads are
/// capped and check that deadline between chunks; a kernel-stalled filesystem
/// syscall cannot be canceled from userspace. Empty is silent absence — no
/// GitHub remote, an observed detached HEAD, or no open PR. Composed only by
/// the desktop Express refresh; the offline Linux reporter makes no read.
pub fn lines_until(path: &Path, displayed: Displayed<'_>, deadline: Instant) -> Vec<String> {
    compose(read_until(path, displayed, deadline))
}

/// The display lines of one composed context (pure, pinned by tests).
fn compose(context: Option<PrContext>) -> Vec<String> {
    let Some(context) = context else {
        return Vec::new();
    };
    let mut lines = vec![headline(&context)];
    lines.extend(detail_lines(&context));
    lines
}

/// Run one child with the earlier of the shared deadline and its own limit.
fn read_output(
    cmd: &mut Command,
    deadline: Option<Instant>,
) -> Result<std::process::Output, String> {
    match deadline {
        Some(deadline) => {
            let child_deadline = deadline.min(Instant::now() + crate::child::CHILD_WAITS);
            cmd.output_bounded_until(child_deadline)
        }
        None => cmd.output_bounded(),
    }
}

fn deadline_expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

/// Test entry point with the original independent per-child bounds.
#[cfg(test)]
fn read_with(
    path: &Path,
    gh: &mut Command,
    sykli: &mut Command,
    displayed: Displayed<'_>,
) -> Option<PrContext> {
    read_with_until(path, gh, sykli, displayed, None)
}

/// Reject queued work before it starts and late results before they render.
fn read_with_until(
    path: &Path,
    gh: &mut Command,
    sykli: &mut Command,
    displayed: Displayed<'_>,
    deadline: Option<Instant>,
) -> Option<PrContext> {
    if deadline_expired(deadline) {
        return Some(PrContext::Unknown(SHARED_DEADLINE_REASON.to_string()));
    }
    let result = read_with_inner(path, gh, sykli, displayed, deadline);
    if deadline_expired(deadline) {
        Some(PrContext::Unknown(SHARED_DEADLINE_REASON.to_string()))
    } else {
        result
    }
}

/// As [`read_until`], with the `gh` and `sykli` commands built by the caller
/// so a test can put fake programs on the answer path and log their argv.
fn read_with_inner(
    path: &Path,
    gh: &mut Command,
    sykli: &mut Command,
    displayed: Displayed<'_>,
    deadline: Option<Instant>,
) -> Option<PrContext> {
    let branch = match current_branch_until(path, deadline) {
        Ok(Some(branch)) => branch,
        // An observed detached HEAD: silent absence.
        Ok(None) => return None,
        // A read that failed, timed out or answered unreadably: said as
        // unknown, never assumed absent.
        Err(reason) => return Some(PrContext::Unknown(one_line(&reason))),
    };
    // The row displays what Brief::read captured; where the checkout
    // moved during the refresh, these lines would answer for another
    // branch or tip than the one displayed — say unknown, never guess.
    if let Some(expected) = displayed.branch
        && !expected.is_empty()
        && expected != branch
    {
        return Some(PrContext::Unknown(one_line(&format!(
            "the checkout moved from {expected} to {branch} during the read; refresh again"
        ))));
    }
    if let Some(expected) = displayed.head {
        match current_head_until(path, deadline) {
            Ok(head) if head == expected => {}
            Ok(head) => {
                return Some(PrContext::Unknown(one_line(&format!(
                    "the checkout moved from {} to {} during the read; refresh again",
                    &expected[..expected.len().min(8)],
                    &head[..head.len().min(8)]
                ))));
            }
            Err(reason) => return Some(PrContext::Unknown(one_line(&reason))),
        }
    }
    let (git_dir, common_dir) = match git_dirs_until(path, deadline) {
        Ok(dirs) => dirs,
        Err(reason) => return Some(PrContext::Unknown(one_line(&reason))),
    };
    match github_remote_until(&git_dir, &common_dir, &branch, deadline) {
        // No GitHub remote in the clone's config: no PR can exist here —
        // silent absence, and no network read where none can answer.
        GitHubRemote::None => None,
        // The config could not be read or parsed, or a GitHub remote's url
        // could not be parsed: whether this clone has a verifiable GitHub
        // remote is unknown. Said as unknown WITHOUT asking `gh` — a read
        // whose scope cannot be verified is not made at all.
        GitHubRemote::Unknown(why) => Some(PrContext::Unknown(why)),
        GitHubRemote::Named { name, owner, repo } => {
            match open_pr_read_until(gh, &branch, &owner, &repo, deadline) {
                // No open PR of this repository for the branch: silent absence.
                Ok(None) => None,
                Ok(Some(pr)) => {
                    let status = match sykli_pr_read_until(sykli, pr.number, &name, deadline) {
                        Ok(record) => StatusRead::Read(record),
                        Err(reason) => StatusRead::Unknown(reason),
                    };
                    Some(PrContext::Open(PrStatus {
                        number: pr.number,
                        branch: pr.head_ref_name.unwrap_or_default(),
                        title: pr.title,
                        state: pr.state,
                        status,
                    }))
                }
                Err(reason) => Some(PrContext::Unknown(reason)),
            }
        }
    }
}

/// The branch checked out at `path`. `Ok(None)` is an OBSERVED detached
/// HEAD — `symbolic-ref -q` exits 1 exactly when HEAD is not a symbolic
/// ref — and reads as silent absence. `Err` is a read that failed, timed
/// out or answered unreadably: said as unknown, never assumed absent.
#[cfg(test)]
fn current_branch(path: &Path) -> Result<Option<String>, String> {
    current_branch_until(path, None)
}

fn current_branch_until(path: &Path, deadline: Option<Instant>) -> Result<Option<String>, String> {
    let out = read_output(
        local("git", path).args(["symbolic-ref", "-q", "--short", "HEAD"]),
        deadline,
    )
    .map_err(|err| format!("cannot read the checked-out branch: {err}"))?;
    match out.status.code() {
        Some(0) => {
            let branch = std::str::from_utf8(&out.stdout)
                .map_err(|_| "git named the checked-out branch in unreadable text".to_string())?
                .trim_end_matches(['\r', '\n']);
            if branch.is_empty() {
                return Err("git named no checked-out branch".to_string());
            }
            Ok(Some(branch.to_string()))
        }
        Some(1) => Ok(None),
        _ => Err(format!("git symbolic-ref failed (exit {})", out.status)),
    }
}

/// The OID of the commit HEAD points at, for the displayed-tip check.
/// `Err` where the read failed or answered unreadably — said as unknown.
fn current_head_until(path: &Path, deadline: Option<Instant>) -> Result<String, String> {
    let out = read_output(local("git", path).args(["rev-parse", "HEAD"]), deadline)
        .map_err(|err| format!("cannot read the checked-out revision: {err}"))?;
    if !out.status.success() {
        return Err(format!("git rev-parse HEAD failed (exit {})", out.status));
    }
    let head = std::str::from_utf8(&out.stdout)
        .map_err(|_| "git rev-parse HEAD answered in unreadable text".to_string())?
        .trim_end_matches(['\r', '\n']);
    if head.len() != 40 || !head.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("git rev-parse HEAD named no commit OID".to_string());
    }
    Ok(head.to_string())
}

/// The worktree's own git dir and the clone's common dir, both absolute.
/// `Err` where the read failed or answered unreadably — said as unknown:
/// no config files can be named, so no remote can be verified, and
/// absence is never assumed.
#[cfg(test)]
fn git_dirs(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    git_dirs_until(path, None)
}

fn git_dirs_until(path: &Path, deadline: Option<Instant>) -> Result<(PathBuf, PathBuf), String> {
    let out = read_output(
        local("git", path).args([
            "rev-parse",
            "--path-format=absolute",
            "--absolute-git-dir",
            "--git-common-dir",
        ]),
        deadline,
    )
    .map_err(|err| format!("cannot name the git directory: {err}"))?;
    if !out.status.success() {
        return Err(format!("git rev-parse failed (exit {})", out.status));
    }
    let text = std::str::from_utf8(&out.stdout)
        .map_err(|_| "git rev-parse answered in unreadable text".to_string())?;
    let mut lines = text.lines();
    let git = PathBuf::from(
        lines
            .next()
            .ok_or_else(|| "git rev-parse named no git directory".to_string())?,
    );
    let common = PathBuf::from(
        lines
            .next()
            .ok_or_else(|| "git rev-parse named no common directory".to_string())?,
    );
    if lines.next().is_some() || !git.is_absolute() || !common.is_absolute() {
        return Err("git rev-parse answered with unexpected paths".to_string());
    }
    Ok((git, common))
}

/// What the clone's config says about a GitHub remote, read from the
/// config files themselves — no git process reads the values. A linked
/// worktree keeps the shared config in the common dir; its own git dir may
/// carry a worktree-specific one.
#[derive(Debug, PartialEq, Eq)]
enum GitHubRemote {
    /// A `[remote "…"]` url names github.com, with the remote's name and
    /// the owner and repository parsed from it — the name pins every later
    /// read (`--repo`, `sykli status --pr … --remote`) to this repository,
    /// and the owner/repository the answer is verified against.
    Named {
        name: String,
        owner: String,
        repo: String,
    },
    /// Every readable config was read and no scope remote names github.com.
    None,
    /// A config could not be read or parsed, or a GitHub remote's url names
    /// no owner/repository: unknown, never assumed either way.
    Unknown(String),
}

/// Read one config without allowing a FIFO or an unbounded file to hold the
/// refresh. O_NONBLOCK makes opening a Unix FIFO return immediately; the
/// metadata check then rejects it before any read. Regular files are capped
/// both from metadata and from the bytes actually returned (for procfs-like
/// files whose metadata length is zero). As with any synchronous filesystem
/// read, a kernel-stalled regular file cannot be interrupted from userspace.
fn read_config_until(path: &Path, deadline: Option<Instant>) -> std::io::Result<String> {
    let expired = || std::io::Error::new(std::io::ErrorKind::TimedOut, SHARED_DEADLINE_REASON);
    let too_large = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "config exceeds the 1 MiB read cap",
        )
    };
    if deadline_expired(deadline) {
        return Err(expired());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let mut file = options.open(path)?;
    if deadline_expired(deadline) {
        return Err(expired());
    }
    let metadata = file.metadata()?;
    if deadline_expired(deadline) {
        return Err(expired());
    }
    if !metadata.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "config is not a regular file",
        ));
    }
    if metadata.len() > CONFIG_READ_CAP as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if deadline_expired(deadline) {
            return Err(expired());
        }
        let want = (CONFIG_READ_CAP + 1 - bytes.len()).min(chunk.len());
        match file.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() > CONFIG_READ_CAP {
                    return Err(too_large());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    if deadline_expired(deadline) {
        return Err(expired());
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
fn github_remote(git_dir: &Path, common_dir: &Path, branch: &str) -> GitHubRemote {
    github_remote_until(git_dir, common_dir, branch, None)
}

fn github_remote_until(
    git_dir: &Path,
    common_dir: &Path,
    branch: &str,
    deadline: Option<Instant>,
) -> GitHubRemote {
    let mut remotes: Vec<(String, String)> = Vec::new();
    let mut branch_remotes: Vec<(String, String)> = Vec::new();
    let mut unreadable: Option<String> = None;
    let mut worktree_config = false;
    let mut has_include = false;
    // Git reads the common config first, then the worktree's own — and,
    // only when extensions.worktreeConfig is set, config.worktree from the
    // worktree's own git dir, whose values override the earlier files for
    // the same key. Reading the same files in the same order keeps the
    // scope the resolution gh itself makes.
    let mut dirs = vec![common_dir];
    if git_dir != common_dir {
        dirs.push(git_dir);
    }
    for dir in dirs {
        let path = dir.join("config");
        match read_config_until(&path, deadline) {
            Ok(text) => match config_scope(&text) {
                Ok(parsed) => {
                    worktree_config |= parsed.worktree_config;
                    has_include |= parsed.has_include;
                    push_first_wins(&mut remotes, parsed.remotes);
                    upsert_all(&mut branch_remotes, parsed.branch_remotes);
                }
                Err(why) => {
                    if unreadable.is_none() {
                        unreadable = Some(format!("{} could not be parsed: {why}", path.display()));
                    }
                }
            },
            Err(error)
                if error.kind() == std::io::ErrorKind::TimedOut && deadline_expired(deadline) =>
            {
                return GitHubRemote::Unknown(SHARED_DEADLINE_REASON.to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if unreadable.is_none() {
                    unreadable = Some(format!("{} could not be read: {error}", path.display()));
                }
            }
        }
    }
    if worktree_config {
        let path = git_dir.join("config.worktree");
        match read_config_until(&path, deadline) {
            Ok(text) => match config_scope(&text) {
                Ok(parsed) => {
                    has_include |= parsed.has_include;
                    push_first_wins(&mut remotes, parsed.remotes);
                    upsert_all(&mut branch_remotes, parsed.branch_remotes);
                }
                Err(why) => {
                    if unreadable.is_none() {
                        unreadable = Some(format!("{} could not be parsed: {why}", path.display()));
                    }
                }
            },
            Err(error)
                if error.kind() == std::io::ErrorKind::TimedOut && deadline_expired(deadline) =>
            {
                return GitHubRemote::Unknown(SHARED_DEADLINE_REASON.to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if unreadable.is_none() {
                    unreadable = Some(format!("{} could not be read: {error}", path.display()));
                }
            }
        }
    }
    // Any config file that could not be read or parsed keeps the scope
    // unverifiable: unknown WITHOUT asking `gh` — a read whose scope
    // cannot be verified is not made at all.
    if let Some(why) = unreadable {
        return GitHubRemote::Unknown(why);
    }
    // A config that includes other files names settings this read does not
    // see: git reads the included file, so the scope cannot be verified
    // while one is present — unknown WITHOUT asking `gh` (the included
    // path is never echoed).
    if has_include {
        return GitHubRemote::Unknown(
            "the config includes other files, which this read does not follow: the scope cannot be verified"
                .to_string(),
        );
    }
    // The scope every read is verified against: the remote the branch
    // tracks, else origin, else the first remote — the same resolution gh
    // itself makes, so a multi-remote clone is never verified against the
    // wrong remote.
    let scope_name = branch_remotes
        .iter()
        .find(|(name, _)| name == branch)
        .map(|(_, remote)| remote.clone())
        .or_else(|| {
            remotes
                .iter()
                .any(|(name, _)| name == "origin")
                .then(|| "origin".to_string())
        })
        .or_else(|| remotes.first().map(|(name, _)| name.clone()));
    let Some(name) = scope_name else {
        return GitHubRemote::None;
    };
    let Some((_, url)) = remotes.iter().find(|(remote, _)| remote == &name) else {
        // The configured remote value is never echoed either: git allows it
        // to be a direct url, which can carry embedded credentials.
        return GitHubRemote::Unknown(
            "the branch's configured remote names no url in the config".to_string(),
        );
    };
    if !github_host(url) {
        // The scope remote is observed not to be GitHub: no GitHub PR scope
        // for this branch — an observed absence, not a guess.
        return GitHubRemote::None;
    }
    match owner_repo_of(url) {
        Some((owner, repo)) => GitHubRemote::Named { name, owner, repo },
        // The raw url is never echoed into a diagnostic: it can carry
        // embedded credentials.
        None => {
            GitHubRemote::Unknown("a GitHub remote's url names no owner/repository".to_string())
        }
    }
}

/// The remotes and branch remotes a git config text declares, from its
/// `[remote "…"]` and `[branch "…"]` sections and no others: a submodule's
/// url or an `insteadOf` base naming github.com is not this clone's remote
/// and must not trigger a `gh` read.
#[derive(Debug, Default)]
struct ConfigScope {
    /// (name, url) in config order; a remote's FIRST url wins (git fetches
    /// from the first).
    remotes: Vec<(String, String)>,
    /// (branch, remote name); single-valued, so a later file overrides.
    branch_remotes: Vec<(String, String)>,
    /// Whether the text sets extensions.worktreeConfig, which makes git
    /// read config.worktree from the worktree's own git dir after these.
    worktree_config: bool,
    /// Whether the text has an `[include]`/`[includeIf]` section, whose
    /// file this read does not follow.
    has_include: bool,
}

/// One setting's value: a bare key is boolean true (git semantics); a
/// string value reads as itself.
#[derive(Debug, PartialEq, Eq)]
enum Setting {
    Bare,
    Text(String),
}

/// Parse one config file. `Err` means the text carries a form this read
/// does not understand where it could decide the scope — the caller then
/// says unknown WITHOUT asking `gh`. The reason names the line only:
/// config values are never echoed (they can carry embedded credentials).
///
/// The parser is a strict subset of git's syntax, fail-closed: plain
/// `key = value` settings (a clean unquoted token or one quoted string),
/// bare keys (boolean true), `[keyword]` and `[keyword "name"]` headers
/// with optional trailing comments, and `#`/`;` comment lines. Line
/// continuations, deprecated dotted headers and includes are NOT followed.
fn config_scope(text: &str) -> Result<ConfigScope, String> {
    let mut scope = ConfigScope::default();
    // (keyword lowercased, subsection) of the current section.
    let mut section: (String, Option<String>) = (String::new(), None);
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let line_no = index + 1;
        if line.ends_with('\\') {
            return Err(format!(
                "line {line_no}: a line continuation is not followed"
            ));
        }
        if line.starts_with('[') {
            let (keyword, subsection) = parse_header(line)
                .ok_or_else(|| format!("line {line_no}: an unreadable section header"))?;
            if keyword == "include" || keyword == "includeif" {
                scope.has_include = true;
            }
            section = (keyword, subsection);
            continue;
        }
        let cared = matches!(
            section.0.as_str(),
            "remote" | "branch" | "extensions" | "include" | "includeif"
        );
        let Some((key, value)) = parse_setting(line) else {
            // An unreadable setting outside a scope-deciding section cannot
            // move the scope; inside one it makes the scope unverifiable.
            if cared {
                return Err(format!("line {line_no}: an unreadable setting"));
            }
            continue;
        };
        match (section.0.as_str(), section.1.as_deref(), key.as_str()) {
            ("remote", Some(name), "url") => {
                push_first_wins(
                    &mut scope.remotes,
                    vec![(name.to_string(), setting_text(&value))],
                );
            }
            ("branch", Some(name), "remote") => {
                upsert_all(
                    &mut scope.branch_remotes,
                    vec![(name.to_string(), setting_text(&value))],
                );
            }
            ("extensions", None, "worktreeconfig") => {
                scope.worktree_config = setting_bool(&value)
                    .ok_or_else(|| format!("line {line_no}: an unreadable worktreeConfig"))?;
            }
            _ => {}
        }
    }
    Ok(scope)
}

/// A section header: `[keyword]` or `[keyword "name"]`, the keyword
/// case-insensitive (as git reads it), the quoted subsection name
/// case-sensitive, with optional trailing whitespace and comment. Any
/// other form — a deprecated dotted header, extra tokens — is unreadable.
fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let close = line.find(']')?;
    let inner = line[1..close].trim();
    let rest = line[close + 1..].trim_start();
    if !rest.is_empty() && !rest.starts_with('#') && !rest.starts_with(';') {
        return None;
    }
    let (keyword, subsection) = match inner.split_once(char::is_whitespace) {
        None => (inner, None),
        Some((keyword, rest)) => {
            let quoted = rest.trim_start().strip_prefix('"')?;
            let (name, after) = parse_quoted(quoted)?;
            if !after.trim().is_empty() {
                return None;
            }
            (keyword, Some(name))
        }
    };
    if keyword.is_empty()
        || !keyword
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    Some((keyword.to_ascii_lowercase(), subsection))
}

/// Parse a quoted string at the start of `text` (which begins just after
/// the opening quote). Returns the value and the rest after the closing
/// quote. Only `\"` and `\\` escapes are honored; any other backslash
/// sequence is unreadable.
fn parse_quoted(text: &str) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((value, &text[i + 1..])),
            '\\' => {
                let (_, next) = chars.next()?;
                if next != '"' && next != '\\' {
                    return None;
                }
                value.push(next);
            }
            c if c.is_control() => return None,
            c => value.push(c),
        }
    }
    None
}

/// One setting line: `key = value`, `key=value`, or a bare `key` (boolean
/// true). The key is lowercased (git variable names are case-insensitive).
/// The value is a clean unquoted token — no whitespace, comment or quote
/// characters, an inline comment preceded by whitespace stripped — or one
/// quoted string; anything else is unreadable.
fn parse_setting(line: &str) -> Option<(String, Setting)> {
    let (key, value) = match line.split_once('=') {
        Some((key, value)) => (key.trim(), Some(value.trim())),
        None => (line.trim(), None),
    };
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let setting = match value {
        None => Setting::Bare,
        Some("") => Setting::Text(String::new()),
        Some(text) if text.starts_with('"') => {
            let (value, rest) = parse_quoted(&text[1..])?;
            let rest = rest.trim_start();
            if !rest.is_empty() && !rest.starts_with('#') && !rest.starts_with(';') {
                return None;
            }
            Setting::Text(value)
        }
        Some(text) => {
            // An inline comment starts at a `#` or `;` at the start or
            // preceded by whitespace (a mid-token `#` is literal to git,
            // and a value carrying one is not a clean token this read
            // accepts).
            let token = match text.char_indices().find(|(i, c)| {
                (*c == '#' || *c == ';') && (*i == 0 || text[..*i].ends_with(char::is_whitespace))
            }) {
                Some((at, _)) => text[..at].trim_end(),
                None => text,
            };
            if token.is_empty()
                || token
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '#' | ';' | '"' | '\'' | '\\'))
            {
                return None;
            }
            Setting::Text(token.to_string())
        }
    };
    Some((key.to_ascii_lowercase(), setting))
}

/// A setting's string value: a bare key reads as boolean true ("true"),
/// as git reads it.
fn setting_text(value: &Setting) -> String {
    match value {
        Setting::Bare => "true".to_string(),
        Setting::Text(text) => text.clone(),
    }
}

/// A setting's boolean value, as git reads booleans.
fn setting_bool(value: &Setting) -> Option<bool> {
    match value {
        Setting::Bare => Some(true),
        Setting::Text(text) => match text.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" | "" => Some(false),
            _ => None,
        },
    }
}

/// A remote's url is multi-valued and git fetches from the FIRST, so the
/// first value wins: a later url line must not move the scope.
fn push_first_wins(into: &mut Vec<(String, String)>, entries: Vec<(String, String)>) {
    for (name, url) in entries {
        if !into.iter().any(|(existing, _)| existing == &name) {
            into.push((name, url));
        }
    }
}

/// `branch.<name>.remote` is single-valued, so a later file overrides.
fn upsert_all(into: &mut Vec<(String, String)>, entries: Vec<(String, String)>) {
    for (name, value) in entries {
        match into.iter_mut().find(|(existing, _)| existing == &name) {
            Some((_, slot)) => *slot = value,
            None => into.push((name, value)),
        }
    }
}

/// Whether a url's host is exactly github.com — scp-like
/// (`[user@]github.com:path`) or URL form (`scheme://[user@]host[:port]/path`).
/// A local path that merely contains the text `github.com`, or a lookalike
/// host, is not GitHub and must not trigger a `gh` read.
fn github_host(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if let Some(at) = lower.find('@') {
        let (user, rest) = lower.split_at(at);
        if !user.contains('/') && rest.starts_with("@github.com:") {
            return true;
        }
    }
    if let Some(scheme) = lower.find("://") {
        let authority = lower[scheme + 3..].split('/').next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or("");
        let host = host.split(':').next().unwrap_or("");
        return host == "github.com";
    }
    false
}

/// The owner and repository a GitHub remote url names, from any of the
/// usual spellings: `git@github.com:owner/repo.git`,
/// `https://github.com/owner/repo(.git)`, `ssh://git@github.com/owner/repo`,
/// with an optional explicit port. Anything else — a bare host, a url with
/// no path, a path deeper than owner/repo — names no verifiable scope. The
/// url itself is never echoed into a diagnostic: it can carry embedded
/// credentials.
fn owner_repo_of(url: &str) -> Option<(String, String)> {
    if !github_host(url) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let at = lower.find("github.com")?;
    let rest = &url[at + "github.com".len()..];
    // After the host, scp-like ':' or URL '/' separates the path. Only a URL
    // form can carry an explicit port (':8443/'), and only then is an
    // all-numeric first segment a port — an all-numeric owner in an scp-like
    // or port-less URL is an owner, not a port.
    let (rest, url_form) = match rest.strip_prefix(':') {
        Some(rest) => (rest, url.contains("://")),
        None => (rest.strip_prefix('/')?, false),
    };
    let rest = if url_form {
        match rest.split_once('/') {
            Some((port, path)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
                path
            }
            _ => rest,
        }
    } else {
        rest
    };
    let path = rest.strip_suffix(".git").unwrap_or(rest);
    let path = path.trim_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

/// What `gh pr list --json` answers, one entry per listed PR, read
/// tolerantly from the JSON value: a PR whose head repository cannot be
/// named is never taken for this clone's.
#[derive(Debug, PartialEq, Eq)]
struct GhPr {
    number: u64,
    title: String,
    state: String,
    head_ref_name: Option<String>,
    head_owner: Option<String>,
    head_repo: Option<String>,
}

impl GhPr {
    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            number: value["number"].as_u64()?,
            title: value["title"].as_str()?.to_string(),
            state: value["state"].as_str()?.to_string(),
            head_ref_name: value["headRefName"].as_str().map(str::to_string),
            head_owner: named(&value["headRepositoryOwner"], "login"),
            head_repo: named(&value["headRepository"], "name"),
        })
    }

    /// Whether this PR's head repository is the clone's own GitHub remote
    /// (case-insensitive, as GitHub logins are): a fork's PR with the same
    /// branch name is never displayed as the local branch's PR.
    fn is_this_repository(&self, owner: &str, repo: &str) -> Option<bool> {
        Some(
            self.head_owner.as_deref()?.eq_ignore_ascii_case(owner)
                && self.head_repo.as_deref()?.eq_ignore_ascii_case(repo),
        )
    }
}

/// A gh JSON value that is either a plain string or an object carrying the
/// named key (`{"login": …}`, `{"name": …}`).
fn named(value: &Value, key: &str) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => map.get(key)?.as_str().map(str::to_string),
        _ => None,
    }
}

/// The open PR of `branch` in this repository, in ONE bounded `gh` read
/// (the caller builds the command through `local()`). `Ok(None)` is the
/// empty answer — no open PR of this repository for the branch, silent
/// absence. Any failure is `Err`: the caller says unknown, never a
/// fabricated status.
#[cfg(test)]
fn open_pr_read(
    cmd: &mut Command,
    branch: &str,
    owner: &str,
    repo: &str,
) -> Result<Option<GhPr>, String> {
    open_pr_read_until(cmd, branch, owner, repo, None)
}

fn open_pr_read_until(
    cmd: &mut Command,
    branch: &str,
    owner: &str,
    repo: &str,
    deadline: Option<Instant>,
) -> Result<Option<GhPr>, String> {
    // One read, scoped explicitly with `--repo github.com/owner/repo` — the
    // [HOST/]OWNER/REPO form — so a different GitHub CLI default repository
    // (GH_REPO, another remote) cannot silently hide the tracked
    // repository's open PR, and a configured GH_HOST (a GitHub Enterprise
    // host) cannot receive the lookup meant for github.com. `--limit 100`
    // (gh's maximum) so the head-repository filter below cannot silently
    // miss a matching PR beyond gh's default 30; the bounded runner's
    // output cap bounds the answer.
    let repo_scope = format!("github.com/{owner}/{repo}");
    let out = read_output(
        cmd.args([
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "open",
            "--limit",
            "100",
            "--repo",
            &repo_scope,
            "--json",
            "number,title,state,url,headRefName,headRepositoryOwner,headRepository",
        ]),
        deadline,
    )
    .map_err(|error| one_line(&format!("gh could not be asked: {error}")))?;
    if !out.status.success() {
        return Err(one_line(&match scrubbed_stderr(&out.stderr).as_str() {
            "" => format!("gh pr list failed (exit {})", out.status),
            said => format!("gh pr list failed (exit {}): {said}", out.status),
        }));
    }
    let value: Value = serde_json::from_slice(&out.stdout)
        .map_err(|error| one_line(&format!("gh pr list answered unreadably: {error}")))?;
    let entries = value
        .as_array()
        .ok_or_else(|| "gh pr list answered unreadably: not a list".to_string())?;
    let listed: Vec<GhPr> = entries
        .iter()
        .map(|entry| {
            GhPr::from_value(entry).ok_or_else(|| {
                "gh pr list answered unreadably: an entry is missing fields".to_string()
            })
        })
        .collect::<Result<_, _>>()?;
    // A listed PR whose head repository gh did not name cannot be verified
    // as this clone's: unknown, never displayed and never read as absence.
    if let Some(pr) = listed
        .iter()
        .find(|pr| pr.head_owner.is_none() || pr.head_repo.is_none())
    {
        return Err(one_line(&format!(
            "gh did not name the head repository of PR #{}; it cannot be verified as this clone's PR",
            pr.number
        )));
    }
    // Only a PR whose head repository is this clone's own remote answers for
    // the local branch; another contributor's fork PR with the same branch
    // name is not it.
    Ok(listed
        .into_iter()
        .find(|pr| pr.is_this_repository(owner, repo) == Some(true)))
}

/// sykli's `sykli-status-pr.v1` record for PR `number`, in one bounded
/// read pinned to the remote `remote` — the same remote the `gh` read was
/// scoped to, so sykli cannot resolve the number in a different default
/// repository and display another repository's review, gate and CI against
/// this PR. An old sykli that does not know `--pr` or `--remote` fails
/// here and reads as unknown — fail-closed, never a guessed status.
#[cfg(test)]
fn sykli_pr_read(cmd: &mut Command, number: u64, remote: &str) -> Result<PrRecord, String> {
    sykli_pr_read_until(cmd, number, remote, None)
}

fn sykli_pr_read_until(
    cmd: &mut Command,
    number: u64,
    remote: &str,
    deadline: Option<Instant>,
) -> Result<PrRecord, String> {
    let number_text = number.to_string();
    let out = read_output(
        cmd.args(["status", "--pr", &number_text, "--json", "--remote", remote]),
        deadline,
    )
    .map_err(|error| one_line(&format!("sykli could not be asked: {error}")))?;
    // The contract's exit codes: 0 the document was emitted (work may be
    // unfinished — read `missing`); 2 the PR could not be resolved at all,
    // no document emitted. Any non-zero exit reads as unknown, never as a
    // readable document.
    if !out.status.success() {
        return Err(one_line(&match scrubbed_stderr(&out.stderr).as_str() {
            "" => format!("sykli status --pr failed (exit {})", out.status),
            said => format!("sykli status --pr failed (exit {}): {said}", out.status),
        }));
    }
    let value: Value = serde_json::from_slice(&out.stdout)
        .map_err(|error| one_line(&format!("sykli status --pr answered unreadably: {error}")))?;
    record_from(&value, number)
}

/// Validate one `sykli-status-pr.v1` record. The policy, fail-closed:
/// - the document must parse, name the schema, and answer for the PR that
///   was asked — otherwise the whole record is unknown;
/// - the `missing` list must be present and an array of strings — the spec
///   keeps every field present, so an absent or malformed list makes the
///   record unreadable, never "nothing missing";
/// - every other part degrades on its own: a word outside the contract's
///   set is `unknown` for that part, a count that is not a number is not
///   displayed, and a `fresh` review without a valid level is `unreadable`
///   — a verdict is never displayed from a record that did not validate.
fn record_from(value: &Value, asked_pr: u64) -> Result<PrRecord, String> {
    if value["schema"].as_str() != Some(SYKLI_PR_SCHEMA) {
        return Err(one_line(&format!(
            "unsupported schema: {}",
            value["schema"].as_str().unwrap_or("none named")
        )));
    }
    match value["pr"].as_u64() {
        Some(number) if number == asked_pr => {}
        Some(other) => {
            return Err(format!("the record answers for PR {other}, not {asked_pr}"));
        }
        None => return Err("the record names no PR".to_string()),
    }
    // The spec keeps every field present ("a missing piece is null, never
    // guessed"); `missing` is an array, always emitted. An absent list is an
    // incomplete document: unreadable, never read as "nothing missing" — an
    // incomplete record must not display a fresh verdict with no outstanding
    // requirements.
    let missing = match value.get("missing") {
        None => return Err("the record names no missing list".to_string()),
        Some(list) => {
            let items = list
                .as_array()
                .ok_or_else(|| "the missing list is not an array".to_string())?;
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "a missing entry is not a string".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    let review = &value["review"];
    let state = match review["state"].as_str() {
        Some("fresh") => ReviewState::Fresh,
        Some("stale") => ReviewState::Stale,
        Some("unreviewed") => ReviewState::Unreviewed,
        Some("unreadable") => ReviewState::Unreadable,
        // The producer says `no-evidence` where a review note is kept on the
        // head tree but its reviewer evidence is unproven — the pre-push hook
        // would refuse it. A note is there that this view cannot read as a
        // verdict: unreadable, and the level is never displayed.
        Some("no-evidence") => ReviewState::Unreadable,
        Some("unknown") => ReviewState::Unknown,
        // A word outside the contract is unknown, never a verdict.
        _ => ReviewState::Unknown,
    };
    // A level is displayed only from a fresh review. A fresh review
    // without a valid level contradicts itself: unreadable, never fine.
    let level = match (state, review["level"].as_str()) {
        (ReviewState::Fresh, Some("fine")) => Some(Level::Fine),
        (ReviewState::Fresh, Some("look")) => Some(Level::Look),
        (ReviewState::Fresh, Some("blocking")) => Some(Level::Blocking),
        (ReviewState::Fresh, _) => {
            return Ok(PrRecord {
                head: head_of(value),
                review: ReviewRecord {
                    state: ReviewState::Unreadable,
                    level: None,
                    blocking: None,
                    look: None,
                },
                gate: gate_of(value),
                ci: ci_of(value),
                missing,
            });
        }
        _ => None,
    };
    let findings = &review["findings"];
    Ok(PrRecord {
        head: head_of(value),
        review: ReviewRecord {
            state,
            level,
            blocking: findings["blocking"].as_u64(),
            look: findings["look"].as_u64(),
        },
        gate: gate_of(value),
        ci: ci_of(value),
        missing,
    })
}

/// The record's head commit, kept only where it looks like an OID: it is
/// rendered next to the verdict, so a value that is not one is not shown.
fn head_of(value: &Value) -> Option<String> {
    value["head"].as_str().and_then(|head| {
        (head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit())).then(|| head.to_string())
    })
}

fn gate_of(value: &Value) -> GateState {
    match value["gate"]["state"].as_str() {
        Some("proven") => GateState::Proven,
        Some("unproven") => GateState::Unproven,
        _ => GateState::Unknown,
    }
}

fn ci_of(value: &Value) -> CiState {
    match value["ci"]["state"].as_str() {
        Some("green") => CiState::Green,
        Some("failing") => CiState::Failing,
        Some("pending") => CiState::Pending,
        _ => CiState::Unknown,
    }
}

/// The child's stderr as one scrubbed line: LEON-PROC says the failure,
/// and the text is producer-controlled, so it is scrubbed for display.
fn scrubbed_stderr(stderr: &[u8]) -> String {
    one_line(&scrub(&String::from_utf8_lossy(stderr)))
}

/// A reason said on one line, capped: it renders inside a single line of
/// the block, so no stderr flood and no newline survives into it.
fn one_line(reason: &str) -> String {
    let flattened: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    flattened.chars().take(200).collect()
}

/// Scrub producer- or gh-supplied text for display (D-16, the same defense
/// in depth the commit-status read applies): terminal controls removed,
/// absolute paths reduced to basenames, whitespace collapsed to single
/// spaces.
fn scrub(text: &str) -> String {
    crate::commit_status::scrub_message(text)
}

/// The PR block's first line: the PR and its state, or the one unknown
/// line. All producer- and gh-supplied text is scrubbed here.
pub fn headline(context: &PrContext) -> String {
    match context {
        PrContext::Unknown(reason) => format!("PR state: unknown ({})", scrub(reason)),
        PrContext::Open(status) => {
            let name = if status.branch.is_empty() {
                &status.title
            } else {
                &status.branch
            };
            format!(
                "PR #{} {} — {}",
                status.number,
                scrub(name),
                scrub(&status.state)
            )
        }
    }
}

/// The block's lines under the headline. Empty for the one-line unknown.
pub fn detail_lines(context: &PrContext) -> Vec<String> {
    let PrContext::Open(status) = context else {
        return Vec::new();
    };
    match &status.status {
        StatusRead::Unknown(reason) => vec![
            "review: unknown · gate: unknown · CI: unknown".to_string(),
            format!("sykli: {}", scrub(reason)),
        ],
        StatusRead::Read(record) => {
            let mut lines = vec![review_line(record), gate_ci_line(record)];
            if !record.missing.is_empty() {
                lines.push(format!(
                    "missing: {}",
                    record
                        .missing
                        .iter()
                        .map(|word| missing_word(word))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            lines
        }
    }
}

/// The review line: the verdict only from a fresh, validated review; the
/// state word alone otherwise — a stale or unreadable review says nothing
/// of the PR as it stands. Every part is a validated token, a hex OID or a
/// count, so no producer text reaches this line unscrubbed.
fn review_line(record: &PrRecord) -> String {
    let review = &record.review;
    match (review.state, review.level) {
        (ReviewState::Fresh, Some(level)) => {
            let mut text = match level {
                Level::Fine => "review: fine".to_string(),
                Level::Look => "review: look".to_string(),
                Level::Blocking => "review: blocking".to_string(),
            };
            if let Some(head) = &record.head {
                text.push_str(&format!(" @ {}", &head[..head.len().min(7)]));
            }
            text.push_str(" (fresh)");
            if let Some(blocking) = review.blocking {
                text.push_str(&format!(" · {blocking} blocking"));
            }
            if let Some(look) = review.look {
                text.push_str(&format!(" · {look} look"));
            }
            text
        }
        // Unreachable from `record_from` (a fresh review without a level
        // reads as unreadable there), kept total all the same.
        (ReviewState::Fresh, None) => "review: unreadable".to_string(),
        (ReviewState::Stale, _) => "review: stale".to_string(),
        (ReviewState::Unreviewed, _) => "review: unreviewed".to_string(),
        (ReviewState::Unreadable, _) => "review: unreadable".to_string(),
        (ReviewState::Unknown, _) => "review: unknown".to_string(),
    }
}

/// The gate and CI line, one line: `gate: proven · CI: green`.
fn gate_ci_line(record: &PrRecord) -> String {
    let gate = match record.gate {
        GateState::Proven => "proven",
        GateState::Unproven => "unproven",
        GateState::Unknown => "unknown",
    };
    let ci = match record.ci {
        CiState::Green => "green",
        CiState::Failing => "failing",
        CiState::Pending => "pending",
        CiState::Unknown => "unknown",
    };
    format!("gate: {gate} · CI: {ci}")
}

/// A `missing` word as the block says it. The words are sykli's; the one
/// the landing gate waits on is said as the wait it is. A word outside the
/// contract's set is displayed scrubbed as emitted, never mapped to a
/// verdict.
fn missing_word(word: &str) -> String {
    match word {
        "owner-word" => "owner word to merge".to_string(),
        other => crate::commit_status::safe_identifier(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::time::Duration;

    const OWNER: &str = "false-systems";
    const REPO: &str = "leon";
    const REMOTE_CONFIG: &str =
        "[remote \"origin\"]\n\turl = git@github.com:false-systems/leon.git\n";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "leon-pr-{tag}-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// A fake program: logs its argv (one per line) to `<name>.argv` beside
    /// the script, answers with the canned stdout and stderr, and exits
    /// `code`.
    fn fake_program(dir: &Path, name: &str, code: i32, stdout: &str, stderr: &str) -> PathBuf {
        let answer = dir.join(format!("{name}.answer"));
        fs::write(&answer, stdout).unwrap();
        let err = dir.join(format!("{name}.stderr"));
        fs::write(&err, stderr).unwrap();
        let script = dir.join(name);
        let log = dir.join(format!("{name}.argv"));
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\ncat \"{}\"\ncat \"{}\" >&2\nexit {code}\n",
                log.display(),
                answer.display(),
                err.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        script
    }

    /// Execute a freshly written script through the existing shell. Directly
    /// exec'ing it can race an inherited write handle on Linux (ETXTBSY).
    fn fake_command(script: &Path) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg(script);
        command
    }

    fn argv_of(dir: &Path, name: &str) -> Option<String> {
        fs::read_to_string(dir.join(format!("{name}.argv"))).ok()
    }

    /// A hermetic git for fixtures: no system or global config, so a
    /// test repo's scope comes only from its own files. (Self-contained:
    /// this module is also compiled into the Linux reporter crate, which
    /// has no `crate::tests`.)
    fn fixture_git(dir: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    }

    /// A real git repo on branch `work` (an unborn HEAD is enough for
    /// symbolic-ref) with `config` appended to .git/config. `detached`
    /// writes a plain OID into HEAD instead.
    fn git_repo(dir: &Path, config: &str, detached: bool) -> PathBuf {
        let root = dir.join("checkout");
        // A fresh repo per call: tests share one temp dir.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let out = fixture_git(&root)
            .args(["init", "-q", "-b", "work"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        let config_path = root.join(".git").join("config");
        let existing = fs::read_to_string(&config_path).unwrap();
        fs::write(&config_path, format!("{existing}\n{config}")).unwrap();
        if detached {
            fs::write(
                root.join(".git").join("HEAD"),
                "0123456789abcdef0123456789abcdef01234567\n",
            )
            .unwrap();
        }
        root.canonicalize().unwrap()
    }

    /// As [`git_repo`], plus one commit on the branch, returning the repo
    /// and its HEAD OID — for the displayed-tip check, which needs a HEAD.
    fn git_repo_committed(dir: &Path, config: &str) -> (PathBuf, String) {
        let root = git_repo(dir, config, false);
        let git = |args: &[&str]| {
            let out = fixture_git(&root)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}: {:?}", args, out.stderr);
            out
        };
        fs::write(root.join("file.txt"), "content\n").unwrap();
        git(&["add", "file.txt"]);
        git(&["commit", "-q", "-m", "tip"]);
        let out = git(&["rev-parse", "HEAD"]);
        let head = String::from_utf8(out.stdout).unwrap().trim().to_string();
        (root, head)
    }

    /// The gh answer for one open PR of this clone, number `number`.
    fn gh_answer(number: u64, owner: &str, repo: &str) -> String {
        json!([{
            "number": number,
            "title": "WP-13 consumer",
            "state": "open",
            "url": "https://example.invalid/pr",
            "headRefName": "work",
            "headRepositoryOwner": {"login": owner},
            "headRepository": {"name": repo},
        }])
        .to_string()
    }

    // ―― The producer's golden fixture (contract test) ――

    /// The producer's golden capture (fixtures/, byte-identical to sykli
    /// main — see the provenance note) validates as a fresh fine record
    /// with the gate proven and CI pending, so `missing` lists `ci`, and
    /// renders as the block says it.
    #[test]
    fn producer_fixture_validates_as_a_fresh_fine_record() {
        let value: Value =
            serde_json::from_str(include_str!("../fixtures/sykli-status-pr.v1.fixture.json"))
                .unwrap();
        let record = record_from(&value, 332).expect("the producer's fixture validates");
        assert_eq!(
            record.head.as_deref(),
            Some("e54aa2c1e6bdd1ee615f2e5da212b96ba26db3cb")
        );
        assert_eq!(record.review.state, ReviewState::Fresh);
        assert_eq!(record.review.level, Some(Level::Fine));
        assert_eq!(record.review.blocking, Some(0));
        assert_eq!(record.review.look, Some(0));
        assert_eq!(record.gate, GateState::Proven);
        assert_eq!(record.ci, CiState::Pending);
        assert_eq!(record.missing, ["ci"]);
        let context = PrContext::Open(PrStatus {
            number: 332,
            branch: "wp13-leon-pr-status".into(),
            title: "WP-13 consumer".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        assert_eq!(headline(&context), "PR #332 wp13-leon-pr-status — open");
        assert_eq!(
            detail_lines(&context),
            [
                "review: fine @ e54aa2c (fresh) · 0 blocking · 0 look",
                "gate: proven · CI: pending",
                "missing: ci",
            ]
        );
    }

    // ―― record_from: fail-closed validation ――

    fn record_doc() -> Value {
        json!({
            "schema": "sykli-status-pr.v1",
            "pr": 11,
            "head": "e54aa2c1e6bdd1ee615f2e5da212b96ba26db3cb",
            "review": {
                "state": "fresh",
                "level": "fine",
                "findings": {"blocking": 0, "look": 2},
            },
            "gate": {"state": "proven", "receipt": "rcpt_abc"},
            "ci": {"state": "green"},
            "missing": [],
        })
    }

    #[test]
    fn a_record_that_does_not_validate_is_unknown_never_a_verdict() {
        // Schema: bumped, missing, or another contract's.
        for doc in [
            json!({"schema": "sykli-status-pr.v2", "pr": 11, "missing": []}),
            json!({"pr": 11, "missing": []}),
            json!({"schema": "sykli-branch-status.v1", "pr": 11, "missing": []}),
        ] {
            let err = record_from(&doc, 11).unwrap_err();
            assert!(err.contains("unsupported schema"), "{doc}: {err}");
        }
        // The record must answer for the PR that was asked.
        assert!(
            record_from(&record_doc(), 12)
                .unwrap_err()
                .contains("answers for PR 11")
        );
        let mut doc = record_doc();
        doc.as_object_mut().unwrap().remove("pr");
        assert!(record_from(&doc, 11).unwrap_err().contains("names no PR"));
        // The missing list must be present and an array of strings — an
        // absent list is never read as "nothing missing".
        let mut doc = record_doc();
        doc.as_object_mut().unwrap().remove("missing");
        assert!(
            record_from(&doc, 11)
                .unwrap_err()
                .contains("names no missing list")
        );
        let mut doc = record_doc();
        doc["missing"] = json!({});
        assert!(record_from(&doc, 11).unwrap_err().contains("not an array"));
        let mut doc = record_doc();
        doc["missing"] = json!(["ci", 3]);
        assert!(record_from(&doc, 11).unwrap_err().contains("not a string"));
    }

    #[test]
    fn review_states_and_words_outside_the_contract_read_fail_closed() {
        // no-evidence: a kept note whose evidence the hook refuses —
        // unreadable, and the level is never displayed.
        let mut doc = record_doc();
        doc["review"]["state"] = json!("no-evidence");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.state, ReviewState::Unreadable);
        assert_eq!(record.review.level, None);
        // A fresh review without a valid level contradicts itself:
        // unreadable, never fine — the record stays readable otherwise.
        let mut doc = record_doc();
        doc["review"].as_object_mut().unwrap().remove("level");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.state, ReviewState::Unreadable);
        assert_eq!(record.review.level, None);
        assert_eq!(record.gate, GateState::Proven);
        let mut doc = record_doc();
        doc["review"]["level"] = json!("approved");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.state, ReviewState::Unreadable);
        // A level beside a non-fresh state is not displayed.
        let mut doc = record_doc();
        doc["review"]["state"] = json!("stale");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.state, ReviewState::Stale);
        assert_eq!(record.review.level, None);
        // Words outside the contract's sets read unknown for that part.
        let mut doc = record_doc();
        doc["review"]["state"] = json!("future-word");
        doc["gate"]["state"] = json!("passed");
        doc["ci"]["state"] = json!("success");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.state, ReviewState::Unknown);
        assert_eq!(record.gate, GateState::Unknown);
        assert_eq!(record.ci, CiState::Unknown);
        // Every recognized word reads as itself.
        for (word, state) in [
            ("fresh", ReviewState::Fresh),
            ("stale", ReviewState::Stale),
            ("unreviewed", ReviewState::Unreviewed),
            ("unreadable", ReviewState::Unreadable),
            ("unknown", ReviewState::Unknown),
        ] {
            let mut doc = record_doc();
            doc["review"]["state"] = json!(word);
            assert_eq!(record_from(&doc, 11).unwrap().review.state, state, "{word}");
        }
        for (word, gate) in [
            ("proven", GateState::Proven),
            ("unproven", GateState::Unproven),
            ("unknown", GateState::Unknown),
        ] {
            let mut doc = record_doc();
            doc["gate"]["state"] = json!(word);
            assert_eq!(record_from(&doc, 11).unwrap().gate, gate, "{word}");
        }
        for (word, ci) in [
            ("green", CiState::Green),
            ("failing", CiState::Failing),
            ("pending", CiState::Pending),
            ("unknown", CiState::Unknown),
        ] {
            let mut doc = record_doc();
            doc["ci"]["state"] = json!(word);
            assert_eq!(record_from(&doc, 11).unwrap().ci, ci, "{word}");
        }
    }

    #[test]
    fn counts_and_head_are_displayed_only_when_they_are_what_they_claim() {
        // A count that is not a number is not displayed, never read as zero.
        let mut doc = record_doc();
        doc["review"]["findings"]["blocking"] = json!("0");
        let record = record_from(&doc, 11).unwrap();
        assert_eq!(record.review.blocking, None);
        assert_eq!(record.review.look, Some(2));
        // The head is rendered only where it looks like an OID.
        for head in [
            "xyz",
            "abc123",
            "e54aa2c1e6bdd1ee615f2e5da212b96ba26db3cbZZ",
            "",
        ] {
            let mut doc = record_doc();
            doc["head"] = json!(head);
            assert_eq!(record_from(&doc, 11).unwrap().head, None, "{head:?}");
        }
        let mut doc = record_doc();
        doc["head"] = json!(null);
        assert_eq!(record_from(&doc, 11).unwrap().head, None);
    }

    // ―― Display: headline and detail lines ――

    #[test]
    fn the_block_renders_each_state_tersely() {
        // The one unknown line, and nothing under it.
        let context =
            PrContext::Unknown("gh pr list failed (exit status: 1): auth required".into());
        assert_eq!(
            headline(&context),
            "PR state: unknown (gh pr list failed (exit status: 1): auth required)"
        );
        assert!(detail_lines(&context).is_empty());
        // An open PR whose sykli read failed: every state unknown, said.
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: "work".into(),
            title: "WP-13 consumer".into(),
            state: "open".into(),
            status: StatusRead::Unknown("sykli status --pr failed (exit status: 2)".into()),
        });
        assert_eq!(headline(&context), "PR #11 work — open");
        assert_eq!(
            detail_lines(&context),
            [
                "review: unknown · gate: unknown · CI: unknown",
                "sykli: sykli status --pr failed (exit status: 2)",
            ]
        );
        // A record with nothing missing says no missing line; the owner
        // word is said as the wait it is.
        let record = record_from(&record_doc(), 11).unwrap();
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: String::new(),
            title: "WP-13 consumer".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        // No branch name: the title heads the line.
        assert_eq!(headline(&context), "PR #11 WP-13 consumer — open");
        assert_eq!(
            detail_lines(&context),
            [
                "review: fine @ e54aa2c (fresh) · 0 blocking · 2 look",
                "gate: proven · CI: green",
            ]
        );
        let mut doc = record_doc();
        doc["missing"] = json!(["owner-word", "re-review"]);
        doc["review"]["state"] = json!("stale");
        let record = record_from(&doc, 11).unwrap();
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: "work".into(),
            title: "t".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        assert_eq!(
            detail_lines(&context),
            [
                "review: stale",
                "gate: proven · CI: green",
                "missing: owner word to merge, re-review",
            ]
        );
        // A blocking fresh review says so, with its counts.
        let mut doc = record_doc();
        doc["review"]["level"] = json!("blocking");
        doc["review"]["findings"] = json!({"blocking": 2, "look": 1});
        let record = record_from(&doc, 11).unwrap();
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: "work".into(),
            title: "t".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        assert_eq!(
            detail_lines(&context)[0],
            "review: blocking @ e54aa2c (fresh) · 2 blocking · 1 look"
        );
    }

    #[test]
    fn producer_text_is_scrubbed_and_reasons_stay_on_one_line() {
        // Terminal controls and absolute paths never reach the display,
        // even from a forged reason (defense in depth, D-16): the escape
        // character is removed and an absolute path is reduced to its
        // basename, so no private root survives.
        let context =
            PrContext::Unknown("bad \u{1b}[31m /Users/yair/secret/path\nnext line".into());
        let line = headline(&context);
        assert!(!line.contains('\u{1b}'), "{line}");
        assert!(!line.contains("/Users/"), "{line}");
        assert!(!line.contains('\n'), "{line}");
        assert!(!line.contains("secret"), "{line}");
        assert!(line.contains("path next line"), "{line}");
        // A missing word outside the contract's set is scrubbed as emitted.
        let mut doc = record_doc();
        doc["missing"] = json!(["/Users/yair/secret"]);
        let record = record_from(&doc, 11).unwrap();
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: "work".into(),
            title: "t".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        let lines = detail_lines(&context);
        assert!(!lines[2].contains("/Users/"), "{}", lines[2]);
        assert!(lines[2].contains("secret"), "{}", lines[2]);
        // one_line caps a reason at 200 characters on one line.
        let long = "x".repeat(300);
        assert_eq!(one_line(&long).len(), 200);
        assert_eq!(one_line("a\nb\tc"), "a b c");
    }

    // ―― GitHub url parsing (credential guard: urls are never echoed) ――

    #[test]
    fn urls_are_parsed_exactly_and_never_echoed_into_diagnostics() {
        for (url, expected) in [
            (
                "git@github.com:false-systems/leon.git",
                Some(("false-systems", "leon")),
            ),
            (
                "https://github.com/false-systems/leon",
                Some(("false-systems", "leon")),
            ),
            (
                "https://github.com/false-systems/leon.git",
                Some(("false-systems", "leon")),
            ),
            (
                "ssh://git@github.com/false-systems/leon",
                Some(("false-systems", "leon")),
            ),
            (
                "https://github.com:8443/false-systems/leon",
                Some(("false-systems", "leon")),
            ),
            // An all-numeric owner is an owner, never mistaken for a port.
            ("git@github.com:12345/repo.git", Some(("12345", "repo"))),
            ("https://github.com/12345/repo.git", Some(("12345", "repo"))),
            // Credentials in the userinfo do not move the host.
            ("https://user:token@github.com/o/r", Some(("o", "r"))),
            // Lookalikes, local paths and unparseable forms name no scope.
            ("https://github.com.evil.com/o/r", None),
            ("https://evil.com/github.com/o/r", None),
            ("/Users/yair/github.com/o/r", None),
            ("github.com:o/r", None),
            ("https://github.com/o/r/extra", None),
            ("https://github.com", None),
            ("https://github.com/", None),
            ("/local/path/repo.git", None),
        ] {
            assert_eq!(
                owner_repo_of(url),
                expected.map(|(o, r)| (o.to_string(), r.to_string())),
                "{url}"
            );
        }
        // github_host judges the host alone: a github.com host with an
        // unparseable path is still GitHub (the scope then reads unknown,
        // never guessed), while a lookalike host or a local path merely
        // containing the text is not.
        for (url, host) in [
            ("git@github.com:o/r.git", true),
            ("https://github.com/o/r", true),
            ("https://github.com/o/r/extra", true),
            ("https://github.com", true),
            ("https://user:token@github.com/o/r", true),
            ("https://github.com.evil.com/o/r", false),
            ("https://evil.com/github.com/o/r", false),
            ("/Users/yair/github.com/o/r", false),
            ("github.com:o/r", false),
            ("/local/path/repo.git", false),
        ] {
            assert_eq!(github_host(url), host, "{url}");
        }
    }

    // ―― The config parser: a strict, fail-closed subset of git's syntax ――

    #[test]
    fn git_config_syntax_is_read_as_git_reads_it() {
        // Remote urls: first value wins; branch remotes: last wins;
        // keywords case-insensitive, subsection names case-sensitive.
        let scope = config_scope(
            "[remote \"origin\"]\n\
             \turl = git@github.com:first/one.git\n\
             \turl = git@github.com:second/two.git\n\
             [REMOTE \"upstream\"]\n\
             \turl = \"https://github.com/up/stream.git\" # inline comment\n\
             [branch \"work\"]\n\
             \tremote = origin\n\
             [branch \"work\"]\n\
             \tremote = upstream\n",
        )
        .unwrap();
        assert_eq!(
            scope.remotes,
            [
                (
                    "origin".to_string(),
                    "git@github.com:first/one.git".to_string()
                ),
                (
                    "upstream".to_string(),
                    "https://github.com/up/stream.git".to_string()
                ),
            ]
        );
        assert_eq!(
            scope.branch_remotes,
            [("work".to_string(), "upstream".to_string())]
        );
        // A bare key is boolean true; comments and blank lines say nothing.
        let scope =
            config_scope("# comment\n; another\n\n[extensions]\n\tworktreeConfig\n").unwrap();
        assert!(scope.worktree_config);
        let scope = config_scope("[extensions]\n\tworktreeConfig = false\n").unwrap();
        assert!(!scope.worktree_config);
        // Includes are seen but not followed.
        assert!(
            config_scope("[include]\n\tpath = /tmp/other\n")
                .unwrap()
                .has_include
        );
        assert!(
            config_scope("[includeIf \"gitdir:~/work\"]\n\tpath = /tmp/other\n")
                .unwrap()
                .has_include
        );
        // Settings outside scope-deciding sections are read leniently.
        assert!(
            config_scope("[core]\n\teditor = \"some editor with spaces\"\n\tweird line here\n")
                .is_ok()
        );
    }

    #[test]
    fn config_forms_the_parser_does_not_understand_make_the_scope_unverifiable() {
        // Line continuations, deprecated dotted headers, unreadable
        // settings inside scope-deciding sections, unreadable values for
        // the keys the read decides on.
        for text in [
            "[remote \"origin\"]\n\turl = git@github.com:o/r.git \\\n\tcontinued\n",
            "[remote.origin]\n\turl = git@github.com:o/r.git\n",
            "[remote \"origin\"]\n\tthis is not a setting\n",
            "[remote \"origin\"]\n\turl = git@github.com:o/r.git extra words\n",
            "[remote \"origin\"]\n\turl = \"unterminated\n",
            "[branch \"work\"]\n\tremote = \"a\\qb\"\n",
            "[extensions]\n\tworktreeConfig = maybe\n",
            "[remote \"origin\"] extra\n\turl = git@github.com:o/r.git\n",
        ] {
            assert!(config_scope(text).is_err(), "{text:?}");
        }
        // …while the same freedom outside those sections stays lenient.
        assert!(config_scope("[core]\n\teditor = a b c\n").is_ok());
        // The reason names the line only — never the config's values.
        let err =
            config_scope("[remote \"origin\"]\n\turl = https://user:secret@github.com/o/r git\n")
                .unwrap_err();
        assert!(!err.contains("secret"), "{err}");
        assert!(err.contains("line 2"), "{err}");
    }

    // ―― Remote scope resolution from the config files ――

    fn config_dirs(dir: &Path, common: &str, worktree: Option<&str>) -> (PathBuf, PathBuf) {
        let common_dir = dir.join("common");
        let git_dir = dir.join("git");
        fs::create_dir_all(&common_dir).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(common_dir.join("config"), common).unwrap();
        if let Some(text) = worktree {
            fs::write(git_dir.join("config.worktree"), text).unwrap();
        }
        (git_dir, common_dir)
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_config_is_rejected_without_waiting_for_a_writer() {
        use std::os::unix::ffi::OsStrExt as _;

        let dir = temp_dir("config-fifo");
        let (git, common) = config_dirs(&dir, "", None);
        let path = common.join("config");
        fs::remove_file(&path).unwrap();
        let native = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(native.as_ptr(), 0o600) }, 0);
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader_git = git.clone();
        let reader_common = common.clone();
        std::thread::spawn(move || {
            let _ = sender.send(github_remote_until(
                &reader_git,
                &reader_common,
                "work",
                Some(Instant::now() + Duration::from_secs(5)),
            ));
        });

        let found = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("a FIFO config read waited for a writer");
        match found {
            GitHubRemote::Unknown(why) => assert!(why.contains("regular file"), "{why}"),
            other => panic!("expected an unreadable config, got {other:?}"),
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_held_fifo_config_is_rejected_before_reading() {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::io::FromRawFd as _;

        let dir = temp_dir("config-held-fifo");
        let path = dir.join("config");
        let native = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(native.as_ptr(), 0o600) }, 0);
        let fd = unsafe { libc::open(native.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        assert!(fd >= 0, "could not hold the FIFO open");
        let _holder = unsafe { fs::File::from_raw_fd(fd) };
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader_path = path.clone();
        std::thread::spawn(move || {
            let _ = sender.send(read_config_until(
                &reader_path,
                Some(Instant::now() + Duration::from_secs(5)),
            ));
        });

        let error = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("a held FIFO config read blocked")
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("regular file"), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_config_over_the_read_cap_is_unknown() {
        let dir = temp_dir("config-cap");
        let path = dir.join("config");
        fs::write(&path, vec![b'#'; CONFIG_READ_CAP + 1]).unwrap();
        let error = read_config_until(&path, None).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("1 MiB"), "{error}");
        let exact = dir.join("exact");
        fs::write(&exact, vec![b'#'; CONFIG_READ_CAP]).unwrap();
        assert_eq!(
            read_config_until(&exact, None).unwrap().len(),
            CONFIG_READ_CAP
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_scope_remote_is_the_branches_own_not_the_first_in_config() {
        let dir = temp_dir("scope");
        let (git, common) = config_dirs(
            &dir,
            "[remote \"origin\"]\n\turl = https://github.com/a/b.git\n\
             [remote \"upstream\"]\n\turl = git@github.com:c/d.git\n\
             [branch \"work\"]\n\tremote = upstream\n",
            None,
        );
        assert_eq!(
            github_remote(&git, &common, "work"),
            GitHubRemote::Named {
                name: "upstream".to_string(),
                owner: "c".to_string(),
                repo: "d".to_string(),
            }
        );
        // No branch section: origin, else the first remote.
        let (git, common) = config_dirs(
            &dir,
            "[remote \"zeta\"]\n\turl = git@github.com:z/last.git\n\
             [remote \"origin\"]\n\turl = https://github.com/a/b.git\n",
            None,
        );
        assert_eq!(
            github_remote(&git, &common, "work"),
            GitHubRemote::Named {
                name: "origin".to_string(),
                owner: "a".to_string(),
                repo: "b".to_string(),
            }
        );
        let (git, common) = config_dirs(
            &dir,
            "[remote \"zeta\"]\n\turl = git@github.com:z/last.git\n",
            None,
        );
        assert_eq!(
            github_remote(&git, &common, "work"),
            GitHubRemote::Named {
                name: "zeta".to_string(),
                owner: "z".to_string(),
                repo: "last".to_string(),
            }
        );
    }

    #[test]
    fn no_github_remote_means_no_gh_ask_at_all() {
        let dir = temp_dir("noremote");
        // No remotes at all.
        let (git, common) = config_dirs(&dir, "[core]\n\tbare = false\n", None);
        assert_eq!(github_remote(&git, &common, "work"), GitHubRemote::None);
        // A scope remote observed not to be GitHub: an observed absence.
        for config in [
            "[remote \"origin\"]\n\turl = git@example.com:o/r.git\n",
            "[remote \"origin\"]\n\turl = /local/path/repo.git\n",
            "[remote \"origin\"]\n\turl = https://github.com.evil.com/o/r.git\n",
        ] {
            let (git, common) = config_dirs(&dir, config, None);
            assert_eq!(
                github_remote(&git, &common, "work"),
                GitHubRemote::None,
                "{config}"
            );
        }
    }

    #[test]
    fn an_unverifiable_scope_says_unknown_without_echoing_values() {
        // A config that cannot be read (here: a directory named config).
        let dir = temp_dir("unreadable");
        let common_dir = dir.join("common");
        let git_dir = dir.join("git");
        fs::create_dir_all(&common_dir).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir(common_dir.join("config")).unwrap();
        match github_remote(&git_dir, &common_dir, "work") {
            GitHubRemote::Unknown(why) => assert!(why.contains("could not be read"), "{why}"),
            other => panic!("expected unknown, got {other:?}"),
        }
        // A config that cannot be parsed.
        let dir = temp_dir("unparseable");
        let (git, common) = config_dirs(&dir, "[remote \"origin\"]\n\tbad line here\n", None);
        match github_remote(&git, &common, "work") {
            GitHubRemote::Unknown(why) => assert!(why.contains("could not be parsed"), "{why}"),
            other => panic!("expected unknown, got {other:?}"),
        }
        // An include: the scope cannot be verified while one is present.
        let dir = temp_dir("include");
        let (git, common) = config_dirs(&dir, "[include]\n\tpath = /tmp/other\n", None);
        match github_remote(&git, &common, "work") {
            GitHubRemote::Unknown(why) => assert!(why.contains("includes other files"), "{why}"),
            other => panic!("expected unknown, got {other:?}"),
        }
        // A branch remote that names no url in the config — the configured
        // value (which can itself be a url with credentials) is not echoed.
        let dir = temp_dir("nobranchurl");
        let (git, common) = config_dirs(
            &dir,
            "[branch \"work\"]\n\tremote = https://user:secret@github.com/o/r.git\n",
            None,
        );
        match github_remote(&git, &common, "work") {
            GitHubRemote::Unknown(why) => {
                assert!(why.contains("names no url"), "{why}");
                assert!(!why.contains("secret"), "{why}");
            }
            other => panic!("expected unknown, got {other:?}"),
        }
        // A GitHub url that names no owner/repository — the raw url (which
        // can carry embedded credentials) is not echoed either.
        let dir = temp_dir("noowner");
        let (git, common) = config_dirs(
            &dir,
            "[remote \"origin\"]\n\turl = https://user:secret@github.com\n",
            None,
        );
        match github_remote(&git, &common, "work") {
            GitHubRemote::Unknown(why) => {
                assert!(why.contains("names no owner/repository"), "{why}");
                assert!(!why.contains("secret"), "{why}");
            }
            other => panic!("expected unknown, got {other:?}"),
        }
    }

    #[test]
    fn the_worktree_config_is_honored_in_gits_own_order() {
        let dir = temp_dir("worktree");
        // extensions.worktreeConfig set: config.worktree is read after the
        // common config — a single-valued branch remote overrides, a
        // multi-valued remote url keeps the FIRST value (git fetches from
        // the first).
        let (git, common) = config_dirs(
            &dir,
            "[extensions]\n\tworktreeConfig = true\n\
             [remote \"origin\"]\n\turl = https://github.com/a/b.git\n\
             [remote \"upstream\"]\n\turl = git@github.com:c/d.git\n\
             [branch \"work\"]\n\tremote = origin\n",
            Some(
                "[remote \"origin\"]\n\turl = git@github.com:other/wrong.git\n\
                 [branch \"work\"]\n\tremote = upstream\n",
            ),
        );
        assert_eq!(
            github_remote(&git, &common, "work"),
            GitHubRemote::Named {
                name: "upstream".to_string(),
                owner: "c".to_string(),
                repo: "d".to_string(),
            }
        );
        // The url kept the common config's first value, not the
        // config.worktree one.
        let (git, common) = config_dirs(
            &dir,
            "[extensions]\n\tworktreeConfig = true\n\
             [remote \"origin\"]\n\turl = https://github.com/a/b.git\n",
            Some("[remote \"origin\"]\n\turl = git@github.com:other/wrong.git\n"),
        );
        assert_eq!(
            github_remote(&git, &common, "work"),
            GitHubRemote::Named {
                name: "origin".to_string(),
                owner: "a".to_string(),
                repo: "b".to_string(),
            }
        );
        // Without the extension, config.worktree is not read at all.
        let (git, common) = config_dirs(
            &dir,
            "[remote \"origin\"]\n\turl = /local/path.git\n",
            Some("[remote \"origin\"]\n\turl = git@github.com:o/r.git\n"),
        );
        assert_eq!(github_remote(&git, &common, "work"), GitHubRemote::None);
    }

    // ―― The two bounded reads, against fake programs ――

    #[test]
    fn gh_is_asked_once_with_the_bounded_reads_argv() {
        let dir = temp_dir("ghargv");
        let gh = fake_program(&dir, "gh", 0, &gh_answer(11, OWNER, REPO), "");
        let mut cmd = fake_command(&gh);
        let found = open_pr_read(&mut cmd, "work", OWNER, REPO).unwrap();
        let pr = found.expect("the matching PR is found");
        assert_eq!(pr.number, 11);
        assert_eq!(pr.title, "WP-13 consumer");
        assert_eq!(pr.state, "open");
        assert_eq!(pr.head_ref_name.as_deref(), Some("work"));
        assert_eq!(
            argv_of(&dir, "gh").unwrap(),
            "pr\nlist\n--head\nwork\n--state\nopen\n--limit\n100\n--repo\ngithub.com/false-systems/leon\n--json\nnumber,title,state,url,headRefName,headRepositoryOwner,headRepository\n"
        );
    }

    #[test]
    fn a_fork_pr_with_the_same_branch_name_is_not_this_branches_pr() {
        let dir = temp_dir("fork");
        // Another contributor's fork: same branch name, different head
        // repository — silent absence, never displayed as the local PR.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(11, "someone-else", "leon"), "");
        let mut cmd = fake_command(&gh);
        assert_eq!(open_pr_read(&mut cmd, "work", OWNER, REPO).unwrap(), None);
        // GitHub logins compare case-insensitively.
        let gh = fake_program(&dir, "gh2", 0, &gh_answer(11, "False-Systems", "LEON"), "");
        let mut cmd = fake_command(&gh);
        assert!(
            open_pr_read(&mut cmd, "work", OWNER, REPO)
                .unwrap()
                .is_some()
        );
        // A listed PR whose head repository gh did not name cannot be
        // verified: unknown, never displayed and never read as absence.
        let answer = json!([{
            "number": 11, "title": "t", "state": "open", "url": "u", "headRefName": "work"
        }])
        .to_string();
        let gh = fake_program(&dir, "gh3", 0, &answer, "");
        let mut cmd = fake_command(&gh);
        let err = open_pr_read(&mut cmd, "work", OWNER, REPO).unwrap_err();
        assert!(err.contains("did not name the head repository"), "{err}");
    }

    #[test]
    fn an_empty_gh_answer_is_absence_and_a_bad_answer_is_unknown() {
        let dir = temp_dir("ghbad");
        // Empty list: no open PR — silent absence.
        let gh = fake_program(&dir, "gh", 0, "[]", "");
        let mut cmd = fake_command(&gh);
        assert_eq!(open_pr_read(&mut cmd, "work", OWNER, REPO).unwrap(), None);
        // Failures and unreadable answers: Err, never a fabricated status.
        let gh = fake_program(&dir, "gh2", 1, "", "auth required\n");
        let mut cmd = fake_command(&gh);
        let err = open_pr_read(&mut cmd, "work", OWNER, REPO).unwrap_err();
        assert!(err.contains("gh pr list failed"), "{err}");
        assert!(err.contains("auth required"), "{err}");
        let gh = fake_program(&dir, "gh3", 0, "not json", "");
        let mut cmd = fake_command(&gh);
        assert!(
            open_pr_read(&mut cmd, "work", OWNER, REPO)
                .unwrap_err()
                .contains("answered unreadably")
        );
        let gh = fake_program(&dir, "gh4", 0, "{\"a\": 1}", "");
        let mut cmd = fake_command(&gh);
        assert!(
            open_pr_read(&mut cmd, "work", OWNER, REPO)
                .unwrap_err()
                .contains("not a list")
        );
        let gh = fake_program(&dir, "gh5", 0, "[{\"title\": \"t\"}]", "");
        let mut cmd = fake_command(&gh);
        assert!(
            open_pr_read(&mut cmd, "work", OWNER, REPO)
                .unwrap_err()
                .contains("missing fields")
        );
        // A gh that cannot be asked at all.
        let mut cmd = Command::new(dir.join("does-not-exist"));
        assert!(
            open_pr_read(&mut cmd, "work", OWNER, REPO)
                .unwrap_err()
                .contains("gh could not be asked")
        );
    }

    #[test]
    fn sykli_is_asked_once_for_the_pr_that_was_found() {
        let dir = temp_dir("sykliargv");
        let fixture = include_str!("../fixtures/sykli-status-pr.v1.fixture.json");
        let sykli = fake_program(&dir, "sykli", 0, fixture, "");
        let mut cmd = fake_command(&sykli);
        let record = sykli_pr_read(&mut cmd, 332, "origin").unwrap();
        assert_eq!(record.review.state, ReviewState::Fresh);
        assert_eq!(record.missing, ["ci"]);
        assert_eq!(
            argv_of(&dir, "sykli").unwrap(),
            "status\n--pr\n332\n--json\n--remote\norigin\n"
        );
        // Exit 2 (the PR could not be resolved): unknown, no document read.
        let sykli = fake_program(&dir, "sykli2", 2, "", "status: not a git repository\n");
        let mut cmd = fake_command(&sykli);
        let err = sykli_pr_read(&mut cmd, 332, "origin").unwrap_err();
        assert!(err.contains("sykli status --pr failed"), "{err}");
        // An old sykli that does not know --pr or --remote fails the read.
        let sykli = fake_program(&dir, "sykli3", 1, "", "error: unexpected argument\n");
        let mut cmd = fake_command(&sykli);
        assert!(sykli_pr_read(&mut cmd, 332, "origin").is_err());
        // Unreadable answers and unvalidating records: unknown.
        let sykli = fake_program(&dir, "sykli4", 0, "not json", "");
        let mut cmd = fake_command(&sykli);
        assert!(
            sykli_pr_read(&mut cmd, 332, "origin")
                .unwrap_err()
                .contains("answered unreadably")
        );
        let sykli = fake_program(
            &dir,
            "sykli5",
            0,
            "{\"schema\": \"sykli-status-pr.v2\"}",
            "",
        );
        let mut cmd = fake_command(&sykli);
        assert!(
            sykli_pr_read(&mut cmd, 332, "origin")
                .unwrap_err()
                .contains("unsupported schema")
        );
        // A sykli that cannot be asked at all.
        let mut cmd = Command::new(dir.join("does-not-exist"));
        assert!(
            sykli_pr_read(&mut cmd, 332, "origin")
                .unwrap_err()
                .contains("sykli could not be asked")
        );
    }

    // ―― End to end: the whole slice against a real git repo and fakes ――

    fn read_e2e(
        dir: &Path,
        root: &Path,
        gh: Option<PathBuf>,
        sykli: Option<PathBuf>,
        displayed: Displayed<'_>,
    ) -> Option<PrContext> {
        read_e2e_bounded(dir, root, gh, sykli, displayed, None)
    }

    fn read_e2e_bounded(
        dir: &Path,
        root: &Path,
        gh: Option<PathBuf>,
        sykli: Option<PathBuf>,
        displayed: Displayed<'_>,
        deadline: Option<Instant>,
    ) -> Option<PrContext> {
        let mut gh_cmd = gh.map_or_else(
            || Command::new(dir.join("gh-missing")),
            |script| fake_command(&script),
        );
        let mut sykli_cmd = sykli.map_or_else(
            || Command::new(dir.join("sykli-missing")),
            |script| fake_command(&script),
        );
        match deadline {
            Some(deadline) => {
                read_with_until(root, &mut gh_cmd, &mut sykli_cmd, displayed, Some(deadline))
            }
            None => read_with(root, &mut gh_cmd, &mut sykli_cmd, displayed),
        }
    }

    #[test]
    fn an_expired_shared_deadline_starts_no_reads() {
        let dir = temp_dir("deadline-expired");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );

        let found = read_e2e_bounded(
            &dir,
            &root,
            Some(gh),
            Some(sykli),
            Displayed::default(),
            Some(Instant::now() - Duration::from_secs(1)),
        );

        assert!(
            matches!(&found, Some(PrContext::Unknown(reason)) if reason.contains(SHARED_DEADLINE_REASON)),
            "{found:?}"
        );
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        assert!(argv_of(&dir, "sykli").is_none(), "sykli was asked");
    }

    #[test]
    fn a_shared_deadline_kills_active_children_and_starts_no_followup() {
        let dir = temp_dir("deadline-active");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        let gh = fake_program(&dir, "gh", 0, "", "");
        fs::write(
            &gh,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nsleep 5\n",
                dir.join("gh.argv").display()
            ),
        )
        .unwrap();
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );
        let started = Instant::now();

        let found = read_e2e_bounded(
            &dir,
            &root,
            Some(gh),
            Some(sykli),
            Displayed::default(),
            Some(started + Duration::from_millis(500)),
        );

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the shared deadline did not stop the read in {:?}",
            started.elapsed()
        );
        assert!(
            matches!(&found, Some(PrContext::Unknown(reason)) if reason.contains(SHARED_DEADLINE_REASON)),
            "{found:?}"
        );
        assert!(argv_of(&dir, "gh").is_some(), "the slow gh never started");
        assert!(
            argv_of(&dir, "sykli").is_none(),
            "sykli started after the shared deadline"
        );
    }

    #[test]
    fn an_open_pr_composes_end_to_end_and_pins_both_reads() {
        let dir = temp_dir("e2e");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );
        let found = read_e2e(&dir, &root, Some(gh), Some(sykli), Displayed::default());
        let status = match found {
            Some(PrContext::Open(status)) => status,
            other => panic!("expected an open PR, got {other:?}"),
        };
        assert_eq!(status.number, 332);
        assert_eq!(status.branch, "work");
        assert_eq!(status.state, "open");
        let StatusRead::Read(record) = &status.status else {
            panic!("expected a readable record, got {:?}", status.status);
        };
        assert_eq!(record.review.level, Some(Level::Fine));
        assert_eq!(record.missing, ["ci"]);
        // Both reads pinned to the clone's own remote.
        assert!(
            argv_of(&dir, "gh")
                .unwrap()
                .contains("--repo\ngithub.com/false-systems/leon\n"),
            "{:?}",
            argv_of(&dir, "gh")
        );
        assert_eq!(
            argv_of(&dir, "sykli").unwrap(),
            "status\n--pr\n332\n--json\n--remote\norigin\n"
        );
    }

    #[test]
    fn silent_absence_never_asks_gh() {
        let dir = temp_dir("absent");
        // No GitHub remote in the config.
        let root = git_repo(&dir, "[core]\n\tbare = false\n", false);
        assert_eq!(
            read_e2e(&dir, &root, None, None, Displayed::default()),
            None
        );
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // A scope remote observed not to be GitHub.
        let root = git_repo(
            &dir,
            "[remote \"origin\"]\n\turl = /local/path.git\n",
            false,
        );
        assert_eq!(
            read_e2e(&dir, &root, None, None, Displayed::default()),
            None
        );
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // A detached HEAD names no branch — an OBSERVED absence.
        let root = git_repo(&dir, REMOTE_CONFIG, true);
        assert_eq!(
            read_e2e(&dir, &root, None, None, Displayed::default()),
            None
        );
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // The helper distinguishes the observed detach from a failed read.
        assert_eq!(current_branch(&root).unwrap(), None);
    }

    #[test]
    fn a_git_read_that_fails_says_unknown_never_silent_absence() {
        let dir = temp_dir("gitfail");
        // A plain directory that is not a Git repository: the branch read
        // fails, and the failure is said as unknown — never assumed absent
        // the way an observed detached HEAD is.
        let root = dir.join("plain");
        fs::create_dir_all(&root).unwrap();
        let found = read_e2e(&dir, &root, None, None, Displayed::default());
        let reason = match found {
            Some(PrContext::Unknown(reason)) => reason,
            other => panic!("expected unknown, got {other:?}"),
        };
        assert!(reason.contains("symbolic-ref"), "{reason}");
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // The helpers say which read failed.
        assert!(current_branch(&root).unwrap_err().contains("symbolic-ref"));
        assert!(git_dirs(&root).unwrap_err().contains("rev-parse"));
        // …while a real repo on a branch reads its branch.
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        assert_eq!(current_branch(&root).unwrap().as_deref(), Some("work"));
    }

    #[test]
    fn a_checkout_that_moved_during_the_read_says_unknown() {
        let dir = temp_dir("moved");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        // The row displays branch "main", but the checkout is on "work":
        // the lines must not answer for another branch than the one
        // displayed — said unknown, and gh is never asked.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let found = read_e2e(
            &dir,
            &root,
            Some(gh),
            None,
            Displayed {
                branch: Some("main"),
                head: None,
            },
        );
        let reason = match found {
            Some(PrContext::Unknown(reason)) => reason,
            other => panic!("expected unknown, got {other:?}"),
        };
        assert!(reason.contains("moved from main to work"), "{reason}");
        assert!(reason.contains("refresh again"), "{reason}");
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // …and where the branch matches the displayed one, the read
        // proceeds end to end.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );
        let found = read_e2e(
            &dir,
            &root,
            Some(gh),
            Some(sykli),
            Displayed {
                branch: Some("work"),
                head: None,
            },
        );
        assert!(matches!(found, Some(PrContext::Open(_))), "{found:?}");
        // No expectation (the row could not confirm a branch): the read
        // proceeds on the branch it observes.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let found = read_e2e(&dir, &root, Some(gh), None, Displayed::default());
        assert!(matches!(found, Some(PrContext::Open(_))), "{found:?}");
    }

    #[test]
    fn a_tip_that_moved_during_the_read_says_unknown() {
        let dir = temp_dir("tipmoved");
        let (root, head) = git_repo_committed(&dir, REMOTE_CONFIG);
        // No branch was confirmed (the case the branch guard cannot
        // see): the row displays the tip OID Brief::read captured, and
        // the checkout has moved on — said unknown, gh never asked.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let displayed = Displayed {
            branch: None,
            head: Some("0123456789abcdef0123456789abcdef01234567"),
        };
        let found = read_e2e(&dir, &root, Some(gh), None, displayed);
        let reason = match found {
            Some(PrContext::Unknown(reason)) => reason,
            other => panic!("expected unknown, got {other:?}"),
        };
        assert!(reason.contains("moved from 01234567"), "{reason}");
        assert!(reason.contains("refresh again"), "{reason}");
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
        // …and where the displayed tip still matches, the read proceeds.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );
        let displayed = Displayed {
            branch: None,
            head: Some(head.as_str()),
        };
        let found = read_e2e(&dir, &root, Some(gh), Some(sykli), displayed);
        assert!(matches!(found, Some(PrContext::Open(_))), "{found:?}");
    }

    #[test]
    fn the_cockpit_lines_are_the_headline_then_the_detail() {
        // Silent absence composes no lines at all.
        assert!(compose(None).is_empty());
        // The one unknown line, and nothing under it.
        assert_eq!(
            compose(Some(PrContext::Unknown("gh failed".into()))),
            ["PR state: unknown (gh failed)"]
        );
        // An open PR: headline first, then review, gate/CI and missing.
        let record = record_from(&record_doc(), 11).unwrap();
        let context = PrContext::Open(PrStatus {
            number: 11,
            branch: "work".into(),
            title: "t".into(),
            state: "open".into(),
            status: StatusRead::Read(record),
        });
        assert_eq!(
            compose(Some(context)),
            [
                "PR #11 work — open",
                "review: fine @ e54aa2c (fresh) · 0 blocking · 2 look",
                "gate: proven · CI: green",
            ]
        );
    }

    #[test]
    fn no_open_pr_is_absence_and_sykli_is_never_asked() {
        let dir = temp_dir("nopr");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        // An empty answer.
        let gh = fake_program(&dir, "gh", 0, "[]", "");
        assert_eq!(
            read_e2e(&dir, &root, Some(gh), None, Displayed::default()),
            None
        );
        assert!(argv_of(&dir, "sykli").is_none(), "sykli was asked");
        // A fork's PR with the same branch name.
        let gh = fake_program(&dir, "gh", 0, &gh_answer(11, "someone-else", "leon"), "");
        assert_eq!(
            read_e2e(&dir, &root, Some(gh), None, Displayed::default()),
            None
        );
        assert!(argv_of(&dir, "sykli").is_none(), "sykli was asked");
    }

    #[test]
    fn a_failed_gh_read_says_unknown_on_one_line() {
        let dir = temp_dir("ghfail");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        let gh = fake_program(&dir, "gh", 1, "", "auth required\n");
        let found = read_e2e(&dir, &root, Some(gh), None, Displayed::default());
        let reason = match found {
            Some(PrContext::Unknown(reason)) => reason,
            other => panic!("expected the one unknown line, got {other:?}"),
        };
        assert!(reason.contains("gh pr list failed"), "{reason}");
        assert!(reason.contains("auth required"), "{reason}");
        assert!(argv_of(&dir, "sykli").is_none(), "sykli was asked");
        // An unverifiable scope says unknown WITHOUT asking gh.
        let dir = temp_dir("ghfailinclude");
        let root = git_repo(&dir, "[include]\n\tpath = /dev/null\n", false);
        let found = read_e2e(&dir, &root, None, None, Displayed::default());
        let reason = match found {
            Some(PrContext::Unknown(reason)) => reason,
            other => panic!("expected unknown, got {other:?}"),
        };
        assert!(reason.contains("includes other files"), "{reason}");
        assert!(argv_of(&dir, "gh").is_none(), "gh was asked");
    }

    #[test]
    fn an_unreadable_status_record_reads_unknown_never_a_verdict() {
        let dir = temp_dir("badrecord");
        let root = git_repo(&dir, REMOTE_CONFIG, false);
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        // sykli fails: the PR is still shown, every state unknown.
        let sykli = fake_program(&dir, "sykli", 2, "", "status: no document\n");
        let found = read_e2e(&dir, &root, Some(gh), Some(sykli), Displayed::default());
        let status = match found {
            Some(PrContext::Open(status)) => status,
            other => panic!("expected an open PR, got {other:?}"),
        };
        let reason = match &status.status {
            StatusRead::Unknown(reason) => reason.clone(),
            other => panic!("expected unknown status, got {other:?}"),
        };
        assert!(reason.contains("sykli status --pr failed"), "{reason}");
        assert_eq!(
            detail_lines(&PrContext::Open(status)),
            [
                "review: unknown · gate: unknown · CI: unknown".to_string(),
                format!("sykli: {reason}"),
            ]
        );
    }

    #[test]
    fn the_branch_tracks_its_own_remote_not_the_first_in_config() {
        let dir = temp_dir("tracked");
        let root = git_repo(
            &dir,
            "[remote \"origin\"]\n\turl = /local/path.git\n\
             [remote \"upstream\"]\n\turl = git@github.com:false-systems/leon.git\n\
             [branch \"work\"]\n\tremote = upstream\n",
            false,
        );
        let gh = fake_program(&dir, "gh", 0, &gh_answer(332, OWNER, REPO), "");
        let sykli = fake_program(
            &dir,
            "sykli",
            0,
            include_str!("../fixtures/sykli-status-pr.v1.fixture.json"),
            "",
        );
        let found = read_e2e(&dir, &root, Some(gh), Some(sykli), Displayed::default());
        assert!(matches!(found, Some(PrContext::Open(_))), "{found:?}");
        assert!(
            argv_of(&dir, "gh")
                .unwrap()
                .contains("--repo\ngithub.com/false-systems/leon\n"),
            "{:?}",
            argv_of(&dir, "gh")
        );
        assert_eq!(
            argv_of(&dir, "sykli").unwrap(),
            "status\n--pr\n332\n--json\n--remote\nupstream\n"
        );
    }
}
