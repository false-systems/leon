//! Display-only projection of Toimija's open sessions, not a second event store.
use super::*;
use crate::local::BoundedOutput;
mod checks;
mod detail;
mod git;
mod workspace;
pub(super) use checks::Checks;
mod route;
pub(super) use detail::Drill;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Default, Clone)]
pub(super) struct Board {
    extra: Snapshot,
    pub(super) combined: std::cell::OnceCell<Snapshot>,
    rows: BTreeMap<String, Worker>,
    gaps: BTreeSet<String>,
    // A transient ps failure is not a scan gap: replacing this state on the
    // next sample must also withdraw the diagnostic and current-activity claim.
    process_error: Option<String>,
    activity_stale: bool,
    // Missing during an incomplete scan is not evidence that a session ended.
    // Keep the task boundary and expected repo paths; never render these sessions.
    missing: BTreeMap<String, Boundary>,
    partial_scans: BTreeSet<String>,
    // Internal drill identity only; never rendered or serialized. Inherited
    // across refreshes so removing old samples never makes an ID reusable.
    next_sample_id: u64,
}

/// A board and the time its process snapshot was collected. Keeping this
/// metadata separate from `ProcessSample` preserves sample equality checks.
pub(super) struct BoardRead {
    pub(super) board: Board,
    pub(super) observe_at: i64,
}

impl BoardRead {
    pub(super) fn install(mut self, previous: Option<&Board>) -> Board {
        self.board.observe(previous, self.observe_at);
        self.board
    }
}

#[derive(Clone)]
struct Boundary {
    followed: BTreeSet<PathBuf>,
    source: String,
    started: i64,
    task_since: i64,
    task: String,
    declared: bool,
}

// A poll can see multiple children. Prefer specific actions over launchers,
// irrespective of ps order. The set describes co-occurrence, not ancestry.
const TOOLS: [(&str, &str, &str); 5] = [
    ("clippy-driver", "Clippy", "Linting Rust"),
    ("rustfmt", "rustfmt", "Formatting Rust"),
    ("rustc", "rustc", "Compiling Rust"),
    ("sykli", "Sykli", "Sykli active"),
    ("cargo", "Cargo", "Cargo active"),
];

const PROCESS_STALE: &str = "Current tool activity unknown; previous samples are stale.";
/// Bound top-level `toimija` readers and their two output-drain threads.
const SESSION_READ_CONCURRENCY: usize = 4;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Tools([bool; TOOLS.len()]);

impl Tools {
    fn seen(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        TOOLS
            .iter()
            .zip(self.0)
            .filter_map(|(&(_, name, action), present)| present.then_some((name, action)))
    }

    fn action(&self) -> &'static str {
        self.seen()
            .next()
            .map_or("Tool active", |(_, action)| action)
    }

    fn names(&self) -> String {
        self.seen()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

fn process_table(processes: &str) -> BTreeMap<u32, (u32, String)> {
    process_table_with(processes, || {})
}

fn process_table_with(
    processes: &str,
    mut operation: impl FnMut(),
) -> BTreeMap<u32, (u32, String)> {
    let mut table = BTreeMap::new();
    for line in processes.lines() {
        operation();
        let Some((pid, tail)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((parent, executable)) = tail.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let (Ok(pid), Ok(parent)) = (pid.parse::<u32>(), parent.parse::<u32>()) else {
            continue;
        };
        let Some(name) = executable.trim().rsplit('/').next() else {
            continue;
        };
        table.insert(pid, (parent, name.to_owned()));
    }
    table
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProcessSample {
    sessions: Vec<(u32, u32, String)>,
    activity: BTreeMap<u32, Tools>,
}

pub(super) struct ProcessRead {
    pub(super) sample: ProcessSample,
    pub(super) observed_at: i64,
}

impl ProcessSample {
    fn parse(processes: &str) -> Self {
        Self::parse_with(processes, || {})
    }

    #[cfg(test)]
    fn parse_counted(processes: &str, operations: &mut usize) -> Self {
        Self::parse_with(processes, || *operations += 1)
    }

    fn parse_with(processes: &str, mut operation: impl FnMut()) -> Self {
        let processes = process_table_with(processes, &mut operation);
        // Index direct children once instead of rescanning the whole table for
        // every launcher. BTreeMap order keeps the session projection stable.
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&pid, (parent, _)) in &processes {
            operation();
            children.entry(*parent).or_default().push(pid);
        }
        let mut relevant = BTreeSet::new();
        for (&pid, (_, name)) in &processes {
            operation();
            if name == "toimija" {
                relevant.insert(pid);
                if let Some(direct) = children.get(&pid) {
                    for child in direct {
                        operation();
                        relevant.insert(*child);
                    }
                }
            }
        }
        let sessions = relevant
            .into_iter()
            .filter_map(|pid| {
                operation();
                let (parent, name) = processes.get(&pid)?;
                Some((pid, *parent, name.clone()))
            })
            .collect();
        let activity = tool_activity_with(&processes, &mut operation);
        Self { sessions, activity }
    }

    pub(super) fn sessions_match(&self, other: &Self) -> bool {
        self.sessions == other.sessions
    }

    pub(super) fn activity_match(&self, other: &Self) -> bool {
        self.activity == other.activity
    }

    pub(super) fn apply_to(&self, board: &mut Board) {
        board.apply_activity(&self.activity);
    }
}

/// Apply one successful process observation and advance its history. Calling
/// this only for activity changes makes an unchanged tool look like it was seen
/// once and leaves its last-seen time stale. Returns true when this sample
/// recovers from a process failure.
pub(super) fn observe_process_sample(
    board: &mut Board,
    previous: Option<&Board>,
    sample: &ProcessSample,
    now: i64,
) -> bool {
    let recovered = board.process_error.is_some() || board.activity_stale;
    sample.apply_to(board);
    board.observe(previous, now);
    recovered
}

fn tool_activity(processes: &BTreeMap<u32, (u32, String)>) -> BTreeMap<u32, Tools> {
    tool_activity_with(processes, || {})
}

fn tool_activity_with(
    processes: &BTreeMap<u32, (u32, String)>,
    mut operation: impl FnMut(),
) -> BTreeMap<u32, Tools> {
    let mut activity = BTreeMap::new();
    for (pid, (_, name)) in processes {
        operation();
        let Some(step) = TOOLS.iter().position(|tool| tool.0 == name.as_str()) else {
            continue;
        };
        let mut current = *pid;
        for _ in 0..32 {
            operation();
            let Some((parent, process_name)) = processes.get(&current) else {
                break;
            };
            if process_name == "leon" {
                // Leon's own bounded readers observe work; they are not
                // tool activity performed by the Toimija session above it.
                break;
            }
            if process_name == "toimija" {
                activity.entry(current).or_insert_with(Tools::default).0[step] = true;
                break;
            }
            current = *parent;
        }
    }
    activity
}

fn exit_error(subject: &str, out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let message = format!("{subject} exited {}", out.status);
    if stderr.trim().is_empty() {
        message
    } else {
        format!("{message}: {}", stderr.trim())
    }
}

fn unix_now() -> i64 {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp()
}

fn ps_output() -> Result<std::process::Output, String> {
    std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output_bounded()
}

pub(super) fn process_sample() -> std::io::Result<ProcessRead> {
    let out = ps_output().map_err(std::io::Error::other)?;
    // Capture in the reader, before parsing and executor/GPUI handoff. The
    // timestamp describes this collection completing, not every process for
    // the whole duration of the command.
    let observed_at = unix_now();
    if !out.status.success() {
        return Err(std::io::Error::other(exit_error("ps", &out)));
    }
    Ok(ProcessRead {
        sample: ProcessSample::parse(&String::from_utf8_lossy(&out.stdout)),
        observed_at,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
    // Stable across board clones and unchanged-sample extensions.
    id: u64,
    first: i64,
    last: i64,
    tools: Tools,
}
#[derive(Clone)]
struct Tip {
    at: i64,
    repo: String,
    commit: String,
    tree: String,
    subject: String,
}

#[derive(Clone)]
struct Worker {
    source: String,
    agent: String,
    task: String,
    place: String,
    started: i64,
    state: &'static str,
    pid: Option<u32>,
    running: Option<Tools>,
    samples: Vec<Sample>,
    // Retain the high-water mark even when a task change clears visible samples.
    sample_floor: i64,
    task_since: i64,
    marker_at: Option<i64>,
    line_no: usize,
    declared: bool,
    checkout: Option<PathBuf>,
    git: Vec<git::Checkout>,
    git_partial: bool,
    roots: BTreeSet<PathBuf>,
    followed: BTreeSet<PathBuf>,
    scope: Vec<String>,
    nearby: Option<Tip>,
}

fn line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Worker {
    fn no_repo_declared(&self) -> bool {
        self.source == "Workspace" && self.scope.is_empty() && self.git.is_empty()
    }

    // Toimija stamps the marker when declaring intent. Only consult it on
    // a task change; ordinary heartbeats aren't steps.
    fn change_time(&self, since: i64, now: i64) -> i64 {
        self.marker_at
            .filter(|&t| t >= since && t <= now)
            .unwrap_or(now)
    }

    fn parse(v: &Value, repo: &str) -> Option<Self> {
        let argv = v["agent"].as_array()?;
        let program = Path::new(argv.first()?.as_str()?).file_name()?.to_str()?;
        let agent = match program {
            "codex" => "Codex",
            "claude" => "Claude",
            "vibe" => "Vibe",
            "opencode" => "OpenCode",
            other => other,
        };
        let branch = v["work"].as_str().filter(|s| !s.is_empty());
        let place = if let Some(b) = branch {
            format!("{repo} / {b}")
        } else {
            v["worktree"]
                .as_str()
                .and_then(|s| Path::new(s).file_name())
                .and_then(|s| s.to_str())
                .unwrap_or(repo)
                .to_owned()
        };
        let task = ["intent", "role", "name"]
            .iter()
            .filter_map(|k| v[*k].as_str())
            .map(line)
            .find(|s| !s.is_empty())
            .or_else(|| branch.map(str::to_owned))
            .or_else(|| {
                v["branch"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|b| format!("Started on {b}"))
            })
            .unwrap_or_else(|| "No task declared".into());
        let state = match (v["liveness"].as_str()?, v["pid_check"].as_str()?) {
            ("stale", _) => "Stale session",
            ("active", "alive") => "Open",
            ("active", "unknown") => "Unconfirmed",
            _ => return None,
        };
        let mut roots = BTreeSet::new();
        let mut scope_labels = Vec::new();
        if let Some(dir) = v["worktree"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute())
        {
            for scope in v["scope"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !scope.is_empty() {
                    let path = dir.join(scope);
                    let relative = path.strip_prefix(dir).unwrap_or(&path);
                    let label = if relative.as_os_str().is_empty() {
                        ".".to_owned()
                    } else {
                        line(&relative.to_string_lossy())
                    };
                    scope_labels.push(label);
                    roots.insert(path);
                }
            }
        }
        Some(Self {
            pid: v["pid"].as_u64().and_then(|n| u32::try_from(n).ok()),
            running: None,
            samples: vec![],
            sample_floor: i64::MIN,
            line_no: 0,
            task_since: v["started_at"].as_i64()?,
            marker_at: v["last_seen_at"].as_i64(),
            declared: v["intent"].as_str().is_some_and(|s| !s.trim().is_empty()),
            roots,
            followed: BTreeSet::new(),
            checkout: v["worktree"]
                .as_str()
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
            git: Vec::new(),
            git_partial: false,
            scope: scope_labels,
            nearby: None,
            agent: line(agent),
            source: if v["found"] == "scope" {
                "Workspace".into()
            } else {
                repo.into()
            },
            place,
            task,
            started: v["started_at"].as_i64()?,
            state,
        })
    }
}

impl Board {
    fn ordered(&self) -> Vec<(&String, &Worker)> {
        let mut rows: Vec<_> = self.rows.iter().collect();
        rows.sort_by_key(|(_, w)| (w.state != "Open", std::cmp::Reverse(w.started)));
        rows
    }
    // A tool that disappeared may have failed. Remember the observation,
    // never turn it into a result or keep it once the session disappears.
    pub(super) fn observe(&mut self, previous: Option<&Self>, now: i64) {
        let mut next_sample_id = previous.map_or(self.next_sample_id, |old| {
            self.next_sample_id.max(old.next_sample_id)
        });
        if !self.partial_scans.is_empty()
            && let Some(previous) = previous
        {
            self.missing = previous.missing.clone();
            for (id, w) in &previous.rows {
                if self.partial_scans.contains(&w.source) && !self.rows.contains_key(id) {
                    self.missing.insert(
                        id.clone(),
                        Boundary {
                            followed: w.followed.clone(),
                            source: w.source.clone(),
                            started: w.started,
                            task_since: w.task_since,
                            task: w.task.clone(),
                            declared: w.declared,
                        },
                    );
                }
            }
            self.missing.retain(|id, old| {
                self.partial_scans.contains(&old.source) && !self.rows.contains_key(id)
            });
        }
        let mut occupied: BTreeSet<_> = previous
            .into_iter()
            .flat_map(|b| &b.rows)
            .filter(|(id, w)| {
                self.rows
                    .get(*id)
                    .is_some_and(|other| w.started == other.started)
            })
            .map(|(_, w)| w.line_no)
            .collect();
        for (id, worker) in &mut self.rows {
            // A clock can move backwards between any two transitions, not just
            // while an unchanged sample is extended. Advance the high-water mark
            // on every observation, including idle ones, before any branch.
            let inherited_floor =
                previous
                    .and_then(|b| b.rows.get(id))
                    .map_or(worker.sample_floor, |old| {
                        old.samples.iter().fold(old.sample_floor, |floor, sample| {
                            floor.max(sample.first).max(sample.last)
                        })
                    });
            worker.sample_floor = worker.sample_floor.max(inherited_floor).max(now);
            let observed_at = worker.sample_floor;
            if let Some(old) = previous
                .and_then(|b| b.rows.get(id))
                .filter(|old| old.started == worker.started)
            {
                worker.line_no = old.line_no;
                worker.check_missing(&old.followed, &mut self.gaps);
                if old.task != worker.task || old.declared != worker.declared {
                    worker.task_since = worker.change_time(old.task_since, now);
                } else {
                    worker.task_since = old.task_since;
                    worker.samples = old.samples.clone();
                    if old.running == worker.running
                        && worker.running.is_some()
                        && let Some(s) = worker.samples.last_mut()
                    {
                        s.last = s.last.max(observed_at);
                        worker.sample_floor = worker.sample_floor.max(s.last);
                        continue;
                    }
                }
            } else {
                worker.line_no = (0..).find(|n| !occupied.contains(n)).unwrap();
                occupied.insert(worker.line_no);
                if let Some(old) = previous
                    .and_then(|b| b.missing.get(id))
                    .filter(|old| old.started == worker.started)
                {
                    worker.check_missing(&old.followed, &mut self.gaps);
                    worker.task_since =
                        if old.task == worker.task && old.declared == worker.declared {
                            old.task_since
                        } else {
                            worker.change_time(old.task_since, now)
                        };
                }
            }
            if let Some(tool) = worker.running {
                worker.sample_floor = observed_at;
                let sample_id = next_sample_id;
                next_sample_id = next_sample_id
                    .checked_add(1)
                    .expect("sample identity space exhausted");
                worker.samples.push(Sample {
                    id: sample_id,
                    first: observed_at,
                    last: observed_at,
                    tools: tool,
                });
                if worker.samples.len() > route::LIMIT + 1 {
                    worker.samples.remove(0);
                }
            }
        }
        self.next_sample_id = next_sample_id;
    }

    fn ingest_sessions_output(&mut self, repo: &str, out: &std::process::Output) {
        if !matches!(out.status.code(), Some(0 | 4)) {
            self.partial_scans.insert(repo.into());
            self.gaps
                .insert(exit_error(&format!("{repo}: sessions"), out));
            return;
        }
        let exit = exit_error(&format!("{repo}: sessions"), out);
        match serde_json::from_slice(&out.stdout) {
            Ok(v) => {
                if out.status.code() == Some(4) || !out.stderr.iter().all(u8::is_ascii_whitespace) {
                    self.gaps.insert(exit);
                }
                self.ingest(repo, &v, !out.status.success());
            }
            Err(error) => {
                self.partial_scans.insert(repo.into());
                self.gaps
                    .insert(format!("{repo}: invalid sessions JSON: {error}; {exit}"));
            }
        }
    }

    fn ingest(&mut self, repo: &str, v: &Value, partial: bool) {
        // Register E-11 consumer pin (owner answer OQ-5): dual-read the
        // unversioned producer, which omits `schema`, and the versioned
        // "toimija-sessions.v1" document, whose field shape this read
        // already follows. Any other schema is a said gap, never a silent
        // misread; the shape changes only through Toimija's version path.
        if let Some(schema) = v.get("schema")
            && schema.as_str() != Some("toimija-sessions.v1")
        {
            self.partial_scans.insert(repo.into());
            self.gaps
                .insert(format!("{repo}: unsupported sessions schema"));
            return;
        }
        if partial || v["coverage"]["status"] != "available" {
            self.partial_scans.insert(repo.into());
            self.gaps.insert(format!("{repo}: partial session list"));
            if let Some(warnings) = v["warnings"].as_array() {
                for warning in warnings {
                    if let Some(message) = warning["message"].as_str() {
                        self.gaps.insert(format!("{repo}: {}", line(message)));
                    }
                }
            }
        }
        for list in std::iter::once(&v["sessions"]).chain(v.get("elsewhere")) {
            let Some(rows) = list.as_array() else {
                self.partial_scans.insert(repo.into());
                self.gaps.insert(format!("{repo}: unreadable session list"));
                continue;
            };
            for v in rows {
                let (Some(id), Some(worker)) = (
                    v["id"].as_str().filter(|s| !s.is_empty()),
                    Worker::parse(v, repo),
                ) else {
                    self.partial_scans.insert(repo.into());
                    self.gaps.insert(format!("{repo}: unreadable session"));
                    continue;
                };
                self.rows.entry(id.into()).or_insert(worker);
            }
        }
    }

    /// Sampling stops only for a completely empty board. Stale or
    /// unconfirmed rows still need activity reconciliation.
    pub(super) fn has_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    pub(super) fn extend_gaps(&mut self, gaps: impl IntoIterator<Item = String>) {
        self.gaps.extend(gaps);
    }

    /// Mark current activity unknown without inventing a stop observation.
    /// Returns whether the visible diagnostic or activity state changed.
    pub(super) fn fail_process(&mut self, error: String) -> bool {
        let changed = self.process_error.as_ref() != Some(&error)
            || !self.activity_stale
            || self.rows.values().any(|worker| worker.running.is_some());
        self.process_error = Some(error);
        self.activity_stale = true;
        for worker in self.rows.values_mut() {
            worker.running = None;
        }
        changed
    }

    pub(super) fn process_diagnostics(&self) -> impl Iterator<Item = &str> {
        self.process_error
            .iter()
            .map(String::as_str)
            .chain(self.activity_stale.then_some(PROCESS_STALE))
    }

    fn diagnostics(&self) -> impl Iterator<Item = &str> {
        self.gaps
            .iter()
            .map(String::as_str)
            .chain(self.process_diagnostics())
    }

    pub(super) fn has_diagnostics(&self) -> bool {
        !self.gaps.is_empty() || self.process_error.is_some() || self.activity_stale
    }

    fn ingest_session_result(
        &mut self,
        repo: &str,
        result: std::thread::Result<Result<std::process::Output, String>>,
    ) {
        match result {
            Ok(Ok(out)) => self.ingest_sessions_output(repo, &out),
            Ok(Err(error)) => {
                self.partial_scans.insert(repo.to_owned());
                self.gaps.insert(format!("{repo}: {error}"));
            }
            Err(_) => {
                self.partial_scans.insert(repo.to_owned());
                self.gaps
                    .insert(format!("{repo}: sessions reader panicked"));
            }
        }
    }

    /// Read through a bounded FIFO window. Joining the oldest handle before
    /// admitting another source bounds live readers and retained output while
    /// preserving declaration-order ingestion and first-source-wins duplicates.
    /// Backpressure behind a slow oldest read is intentional: admitting every
    /// later completion would merely move unbounded use from threads to buffers.
    fn read_sessions_with(
        &mut self,
        sources: &[(String, PathBuf)],
        limit: usize,
        read: impl Fn(&Path) -> Result<std::process::Output, String> + Sync,
    ) {
        let limit = limit.clamp(1, SESSION_READ_CONCURRENCY);
        std::thread::scope(|scope| {
            let mut pending: VecDeque<(
                String,
                std::thread::ScopedJoinHandle<'_, Result<std::process::Output, String>>,
            )> = VecDeque::new();
            for (repo, path) in sources {
                if pending.len() == limit {
                    let (repo, handle) = pending.pop_front().expect("a full reader window");
                    self.ingest_session_result(&repo, handle.join());
                }
                let repo = String::clone(repo);
                let path = PathBuf::clone(path);
                let read = &read;
                pending.push_back((repo, scope.spawn(move || read(&path))));
            }
            while let Some((repo, handle)) = pending.pop_front() {
                self.ingest_session_result(&repo, handle.join());
            }
        });
    }

    /// Finish the slow checkout/workspace phase before collecting process
    /// state. Overlapping those reads could report a tool that exited during
    /// enrichment as running. The returned timestamp is captured with this
    /// final process attempt, not later when the GUI installs the board.
    fn complete_read_with(
        mut board: Self,
        enrich: impl FnOnce(&mut Self),
        process: impl FnOnce() -> Result<std::process::Output, String>,
    ) -> BoardRead {
        enrich(&mut board);
        let observe_at = if board.has_rows() {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(process));
            let observed_at = unix_now();
            match out {
                Ok(Ok(out)) if out.status.success() => {
                    board.running(&String::from_utf8_lossy(&out.stdout));
                }
                Ok(Ok(out)) => {
                    board.fail_process(exit_error("Running tools", &out));
                }
                Ok(Err(error)) => {
                    board.fail_process(format!("Running tools unavailable: {error}"));
                }
                Err(_) => {
                    board.fail_process("Running tools reader panicked".into());
                }
            }
            observed_at
        } else {
            unix_now()
        };
        BoardRead { board, observe_at }
    }

    pub(super) fn read(paths: &[(String, PathBuf)], workspace: Option<&Path>) -> BoardRead {
        let mut board = Self::default();
        let sources: Vec<_> = std::iter::once(("Workspace".to_owned(), PathBuf::from("/")))
            .chain(paths.iter().cloned())
            .collect();
        board.read_sessions_with(&sources, SESSION_READ_CONCURRENCY, |path| {
            let mut cmd = crate::local::local("toimija", path);
            cmd.args(["sessions", "--json"]);
            if path == Path::new("/") {
                cmd.arg("--outside-repos");
            }
            cmd.output_bounded()
        });
        Self::complete_read_with(
            board,
            |board| {
                if board
                    .rows
                    .values()
                    .any(|w| w.checkout.is_some() || !w.roots.is_empty())
                {
                    for (repo, path) in paths {
                        if board.scoped_tips(repo, path, false).is_none() {
                            // We cannot know which scoped paths a missing clone would
                            // have matched. Don't summarize the others as a full set.
                            for worker in board.rows.values_mut() {
                                worker.git_partial = true;
                            }
                            board
                                .gaps
                                .insert(format!("{repo}: checkout activity incomplete"));
                        }
                    }
                }
                if let Some(root) = workspace {
                    board.follow(root, paths);
                }
            },
            ps_output,
        )
    }

    fn apply_activity(&mut self, activity: &BTreeMap<u32, Tools>) {
        self.process_error = None;
        self.activity_stale = false;
        for worker in self.rows.values_mut() {
            worker.running = if worker.state == "Open" {
                worker.pid.and_then(|pid| activity.get(&pid)).copied()
            } else {
                None
            };
        }
    }

    // Sample executable names only. Walk back to the nearest launcher,
    // never credit a nested agent's tools to its parent.
    fn running(&mut self, processes: &str) {
        let parents = process_table(processes);
        let activity = tool_activity(&parents);
        self.apply_activity(&activity);
    }

    // A folder declaration isn't authorship. Read only commits in the
    // configured clone. Only Git's worktree list supplies status paths.
    fn scoped_tips(&mut self, repo: &str, path: &Path, temporary: bool) -> Option<()> {
        let eligible = |w: &Worker| !temporary || w.follows(path);
        let out = crate::local::local("git", path)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output_bounded()
            .ok()?;
        (out.status.success() && out.stderr.is_empty() && !out.stdout.is_empty()).then_some(())?;
        let mut root = None;
        let mut tips = BTreeMap::new();
        let common = crate::local::git_dir(path)?;
        for field in out.stdout.split(|b| *b == 0) {
            if let Some(raw) = field.strip_prefix(b"worktree ") {
                let dir = PathBuf::from(std::str::from_utf8(raw).ok()?);
                let mut status = None;
                for worker in self.rows.values_mut().filter(|w| {
                    eligible(w) && (w.checkout.as_ref() == Some(&dir) || w.roots.contains(&dir))
                }) {
                    let checkout =
                        status.get_or_insert_with(|| git::Checkout::read(repo, &dir, &common));
                    worker.git.push(checkout.clone());
                }
                root = Some(dir);
            } else if let Some(hash) = field.strip_prefix(b"HEAD ")
                && let Some(dir) = root.take()
                && self
                    .rows
                    .values()
                    .any(|w| eligible(w) && w.roots.contains(&dir))
                && matches!(hash.len(), 40 | 64)
                && hash.iter().all(u8::is_ascii_hexdigit)
                && hash.iter().any(|b| *b != b'0')
            {
                tips.entry(std::str::from_utf8(hash).ok()?)
                    .or_insert_with(Vec::new)
                    .push(dir);
            }
        }
        if tips.is_empty() {
            return Some(());
        }
        let log = crate::local::local("git", path)
            .args([
                "--no-replace-objects",
                "log",
                "--no-walk",
                "--no-show-signature",
                "--no-patch",
                "--no-notes",
                "--format=%H%x00%T%x00%ct%x00%s",
            ])
            .args(tips.keys())
            .arg("--")
            .output_bounded()
            .ok()?;
        log.status.success().then_some(())?;
        for entry in String::from_utf8_lossy(&log.stdout).lines() {
            let mut fields = entry.splitn(4, '\0');
            let commit = fields.next()?;
            let dirs = tips.get(commit)?;
            let tree = fields.next()?;
            let at = fields.next()?.parse().ok()?;
            let subject: String = fields.next()?.chars().take(120).collect();
            for worker in self.rows.values_mut() {
                if eligible(worker)
                    && at >= worker.started
                    && dirs.iter().any(|p| worker.roots.contains(p))
                    && worker.nearby.as_ref().is_none_or(|t| at > t.at)
                {
                    worker.nearby = Some(Tip {
                        at,
                        repo: repo.into(),
                        commit: commit.into(),
                        tree: tree.into(),
                        subject: subject.clone(),
                    });
                }
            }
        }
        Some(())
    }
}

impl Leon {
    pub(super) fn live(&mut self, cx: &mut Context<Self>) -> Div {
        let mut page = col().size_full().bg(rgb(route::STOCK)).child(route::header(
            cx,
            self.drill.is_some(),
            self.copied,
        ));
        let Some(board) = &self.board else {
            return page.child(div().mx_8().child(title("Reading open sessions…")));
        };
        let data = board.live_data(&self.data);
        if let Some(drill) = &self.drill {
            return page.child(detail::page(
                drill,
                board,
                data,
                &mut self.checks,
                &self.library.checkouts,
                cx,
            ));
        }
        self.checks = Checks::default();
        let mut list = col()
            .mx_8()
            .flex_1()
            .min_h_0()
            .id("live")
            .overflow_y_scroll();
        page = page.child(route::headings());
        if board.rows.is_empty() {
            let empty = if !board.has_diagnostics() {
                "No open Toimija sessions in the selected checkouts or outside repositories."
            } else {
                "No sessions visible. Some sources are unavailable."
            };
            list = list.child(div().py_6().child(title(empty)));
        }
        let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp();
        for (id, w) in board.ordered() {
            list = list.child(route::lane(w, id, data, now, cx, None));
        }
        for diagnostic in board.diagnostics() {
            list = list.child(div().py_2().child(label(diagnostic.to_owned(), RUST)));
        }
        if !self.data.incomplete.is_empty() {
            list = list.child(label(
                format!(
                    "Partial progress: {}",
                    self.data
                        .incomplete
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                RUST,
            ));
        }
        page.child(list)
    }
}

fn ago(seconds: i64) -> String {
    match seconds {
        ..0 => "time unknown".into(),
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        _ => format!("{}h ago", seconds / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::{Board, Event, Path, PathBuf, Snapshot, Value, route};
    use serde_json::json;

    fn tool(program: &str) -> super::Tools {
        super::Tools(super::TOOLS.map(|t| t.0 == program))
    }

    pub(super) fn session(id: &str, pid: u32) -> Value {
        json!({"agent":["/bin/codex","--model","example-v1","private prompt"],
            "id":id,"started_at":100,"pid":pid,"worktree":"/work","scope":["project"],
            "intent":"Fix tests","pid_check":"alive","liveness":"active"})
    }

    fn output(code: i32, stdout: &[u8], stderr: &[u8]) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    #[test]
    fn session_reads_respect_the_concurrency_bound() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let sources: Vec<_> = (0..9)
            .map(|index| {
                (
                    format!("repo{index}"),
                    PathBuf::from(format!("/repo{index}")),
                )
            })
            .collect();
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);
        let mut board = Board::default();
        board.read_sessions_with(&sources, 2, |_| {
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            maximum.fetch_max(current, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(output(
                0,
                br#"{"coverage":{"status":"available"},"sessions":[]}"#,
                b"",
            ))
        });
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(board.gaps.is_empty(), "{:?}", board.gaps);
    }

    #[test]
    fn duplicate_sessions_follow_declaration_not_completion_order() {
        let mut first = session("shared", 10);
        first["intent"] = Value::String("First declaration".into());
        let mut second = session("shared", 10);
        second["intent"] = Value::String("Later declaration".into());
        let sources = vec![
            ("first".to_owned(), PathBuf::from("/first")),
            ("second".to_owned(), PathBuf::from("/second")),
        ];
        let mut board = Board::default();
        board.read_sessions_with(&sources, 2, |path| {
            let selected = if path == Path::new("/first") {
                // Let the later source finish first; ingestion must not follow it.
                std::thread::sleep(std::time::Duration::from_millis(100));
                &first
            } else {
                &second
            };
            let payload = serde_json::to_vec(&serde_json::json!({
                "coverage": {"status": "available"},
                "sessions": [selected.clone()]
            }))
            .unwrap();
            Ok(output(0, &payload, b""))
        });
        assert_eq!(board.rows["shared"].task, "First declaration");
    }

    #[test]
    fn process_snapshot_follows_checkout_reads() {
        let events = std::cell::RefCell::new(Vec::new());
        let mut board = Board::default();
        board.ingest(
            "demo",
            &serde_json::json!({"sessions":[session("a",10)]}),
            false,
        );
        let read = Board::complete_read_with(
            board,
            |_| events.borrow_mut().push("checkout"),
            || {
                events.borrow_mut().push("ps");
                Ok(output(0, b"10 1 toimija\n11 10 codex\n", b""))
            },
        );
        assert_eq!(events.into_inner(), ["checkout", "ps"]);
        assert!(read.board.rows["a"].running.is_none());
    }

    #[test]
    fn process_panics_become_a_diagnostic() {
        let mut board = Board::default();
        board.ingest(
            "demo",
            &serde_json::json!({"sessions":[session("a",10)]}),
            false,
        );
        let read = Board::complete_read_with(
            board,
            |_| {},
            || -> Result<std::process::Output, String> {
                panic!("injected ps panic");
            },
        );
        assert_eq!(
            read.board.process_error.as_deref(),
            Some("Running tools reader panicked")
        );
        assert!(read.board.activity_stale);
    }

    #[test]
    fn board_installation_uses_the_process_capture_timestamp() {
        let mut previous = Board::default();
        previous.ingest(
            "demo",
            &serde_json::json!({"sessions":[session("a",10)]}),
            false,
        );
        previous.running("10 1 toimija\n11 10 codex\n12 11 cargo\n");
        previous.observe(None, 100);

        let mut board = Board::default();
        board.ingest(
            "demo",
            &serde_json::json!({"sessions":[session("a",10)]}),
            false,
        );
        board.running("10 1 toimija\n11 10 codex\n12 11 cargo\n");
        let installed = super::BoardRead {
            board,
            observe_at: 110,
        }
        .install(Some(&previous));
        let samples = &installed.rows["a"].samples;
        assert_eq!((samples[0].first, samples[0].last), (100, 110));
    }

    #[test]
    fn workspace_deduplication_does_not_merge_two_agents_in_the_same_directory() {
        let mut a = session("a", 10);
        a["scope"] = json!(["project", "client/src", "/work/backend/src"]);
        let mut b = session("b", 20);
        b["agent"] = json!(["codex", "exec", "private", "--model", "not metadata"]);
        b["intent"] = Value::Null;
        let mut board = Board::default();
        board.ingest(
            "outside",
            &json!({"coverage":{"status":"available"},"sessions":[a,b]}),
            false,
        );
        board.ingest(
            "project",
            &json!({"sessions":[],"elsewhere":[a],"warnings":[{"message":"marker unreadable"}]}),
            true,
        );
        assert_eq!(board.rows.len(), 2);
        let w = &board.rows["a"];
        assert_eq!(w.agent, "Codex");
        assert_eq!(w.task, "Fix tests");
        assert_eq!(w.scope, ["project", "client/src", "backend/src"]);
        assert!(w.roots.contains(Path::new("/work/project")));
        assert!(!w.roots.contains(Path::new("/work")));
        assert_eq!(board.rows["b"].agent, "Codex");
        assert_eq!(board.rows["b"].task, "No task declared");
        assert!(board.gaps.contains("project: marker unreadable"));
    }

    #[test]
    fn branch_only_sessions_name_the_launch_branch_without_claiming_it_is_current() {
        let mut a = session("a", 10);
        a["intent"] = Value::Null;
        a["branch"] = json!("fix/queue");
        let worker = super::Worker::parse(&a, "demo").unwrap();
        assert_eq!(worker.task, "Started on fix/queue");
        a["work"] = json!("fix/second");
        assert_eq!(super::Worker::parse(&a, "demo").unwrap().task, "fix/second");
    }

    #[test]
    fn cargo_does_not_hide_the_work_it_launched() {
        for rows in [
            "13 12 clippy-driver\n12 11 cargo\n11 10 sykli",
            "11 10 sykli\n12 11 cargo\n13 12 clippy-driver",
        ] {
            let mut board = Board::default();
            board.ingest("project", &json!({"sessions":[session("a",10)]}), false);
            board.running(&format!("10 1 toimija\n{rows}"));
            board.observe(None, 115);
            let worker = &board.rows["a"];
            let data = Snapshot::default();
            let stops = route::steps(worker, "a", &data);
            assert_eq!(stops[0].caption(), "Linting Rust");
            let (_, evidence) = stops[0].detail(&data, 120);
            assert!(
                evidence.contains("Clippy")
                    && evidence.contains("Cargo")
                    && evidence.contains("Sykli")
            );
        }
    }

    #[test]
    fn leon_pr_status_sykli_readers_are_not_agent_activity() {
        let sample = super::ProcessSample::parse(
            "10 1 toimija\n11 10 codex\n12 11 cargo\n20 10 leon\n21 20 sykli\n22 20 sykli\n",
        );
        assert_eq!(sample.activity.get(&10), Some(&tool("cargo")));
    }

    #[test]
    fn nested_and_unknown_workers_do_not_advance_the_parent() {
        let mut board = Board::default();
        let mut stale = session("stale", 30);
        stale["liveness"] = json!("stale");
        board.ingest(
            "project",
            &json!({"sessions":[session("a",10),session("b",20),stale]}),
            false,
        );
        board.running("10 1 /bin/toimija\n11 10 codex\n20 11 /Tool Suite/toimija\n22 20 /bin/cargo\n30 1 toimija\n31 30 rustc\n40 11 toimija\n41 40 rustc");
        assert_eq!(board.rows["b"].running, Some(tool("cargo")));
        assert!(board.rows["a"].running.is_none());
        assert!(board.rows["stale"].running.is_none());
        board.observe(None, 150);
        let mut next = Board::default();
        next.ingest(
            "project",
            &json!({"sessions":[session("b",20),session("c",21)]}),
            false,
        );
        next.observe(Some(&board), 160);
        assert_eq!(next.rows["b"].running, None);
        assert_eq!(
            next.rows["b"].samples,
            [super::Sample {
                id: 0,
                first: 150,
                last: 150,
                tools: tool("cargo")
            }]
        );
        assert!(next.rows["c"].samples.is_empty());
        assert!(!next.rows.contains_key("a"));
    }

    #[test]
    fn a_check_between_the_intent_update_and_next_poll_stays_visible() {
        let mut a = session("a", 10);
        let mut before = Board::default();
        before.ingest("demo", &json!({"sessions":[a]}), false);
        before.observe(None, 120);
        a["intent"] = json!("Next fix");
        a["last_seen_at"] = json!(122);
        let mut after = Board::default();
        after.ingest("demo", &json!({"sessions":[a]}), false);
        after.observe(Some(&before), 125);
        let records = Snapshot {
            events: [124, 121]
                .map(|t| Event {
                    at: chrono::DateTime::from_timestamp(t, 0).unwrap(),
                    operation: "a".into(),
                    kind: "check.finished".into(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        assert!(
            matches!(route::steps(&after.rows["a"],"a",&records).as_slice(),[route::Step::Record(e)] if e.at.timestamp()==124)
        );
    }

    #[test]
    fn route_follows_retries_and_resets_when_the_task_changes() {
        let scan = |previous: Option<&Board>, task: &str, tool, at| {
            let mut board = Board::default();
            let mut s = session("a", 10);
            s["intent"] = json!(task);
            board.ingest("demo", &json!({"sessions":[s]}), false);
            board.rows.get_mut("a").unwrap().running = tool;
            board.observe(previous, at);
            board
        };
        let start = scan(None, "Fix tests", Some(tool("rustc")), 115);
        let same = scan(Some(&start), "Fix tests", Some(tool("rustc")), 120);
        assert_eq!(
            same.rows["a"].samples,
            [super::Sample {
                id: 0,
                first: 115,
                last: 120,
                tools: tool("rustc")
            }]
        );
        let pause = scan(Some(&same), "Fix tests", None, 125);
        let retry = scan(Some(&pause), "Fix tests", Some(tool("rustc")), 130);
        let after = scan(Some(&retry), "Fix tests", None, 140);
        let result = |at, status: &str| Event {
            operation: "a".into(),
            kind: "check.finished".into(),
            at: chrono::DateTime::from_timestamp(at, 0).unwrap(),
            status: status.into(),
            ..Default::default()
        };
        let data = Snapshot {
            events: vec![result(140, "passed"), result(121, "failed")],
            ..Default::default()
        };
        let stops = route::steps(&after.rows["a"], "a", &data);
        assert!(
            matches!(stops.as_slice(),[route::Step::Tool(super::Sample{last:120,..},false),route::Step::Record(e),route::Step::Tool(super::Sample{last:130,..},false),route::Step::Record(f)] if e.status=="failed" && f.status=="passed")
        );
        let new = scan(Some(&after), "Write docs", None, 145);
        assert!(route::steps(&new.rows["a"], "a", &data).is_empty());
        let mut missed = Board::default();
        missed.ingest("demo", &json!({"sessions":[]}), true);
        missed.observe(Some(&new), 150);
        assert!(missed.rows.is_empty());
        let back = scan(Some(&missed), "Write docs", None, 155);
        assert!(route::steps(&back.rows["a"], "a", &data).is_empty());
        let mut unrelated = Board::default();
        unrelated.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[]}),
            false,
        );
        unrelated.ingest("other", &json!({"sessions":[]}), true);
        unrelated.observe(Some(&missed), 155);
        assert!(unrelated.missing.is_empty());
    }

    #[test]
    fn parentless_checks_follow_the_launch_not_every_agent_on_the_same_work() {
        let work = "wid.0123456789abcdef0123456789abcdef";
        let mut raw = json!({
            "id":"a".repeat(64),"source":"sykli","type":"check.finished",
            "schema_id":"sdlc.check.finished","schema_version":"1",
            "timestamp":"1970-01-01T00:02:00Z","severity":"info",
            "correlation_keys":["101-2",work],
            "data":{"commit":null,"dirty":true,"tree":"d".repeat(40),
                "run":"e".repeat(64),"outcome":"passed"}
        });
        let parse = |v: &Value| Event::parse("demo", false, v).unwrap();
        let check = parse(&raw);
        assert_eq!(check.operation, "101-2");
        assert!(check.parent.is_empty());
        assert_eq!(check.work, work);
        let worker = super::Worker::parse(&session("101-2", 2), "demo").unwrap();
        let snapshot = Snapshot {
            events: vec![check],
            ..Default::default()
        };
        assert!(!snapshot.partial_links("demo", None));
        assert_eq!(route::steps(&worker, "101-2", &snapshot).len(), 1);
        assert!(route::steps(&worker, "101-3", &snapshot).is_empty());
        for keys in [
            json!([work]),
            json!(["101-2", "101-3"]),
            json!(["bad"]),
            json!(["101-"]),
            json!(["101-2-3"]),
        ] {
            raw["correlation_keys"] = keys;
            assert!(parse(&raw).operation.is_empty());
        }
        raw["correlation_keys"] = json!(["101-2"]);
        raw["causation_id"] = json!("work-101-3");
        assert!(parse(&raw).operation.is_empty());
    }

    #[test]
    fn a_shared_goal_or_heartbeat_is_not_a_completed_session_step() {
        let event = Event {
            operation: "a".into(),
            work: "common".into(),
            kind: "check.finished".into(),
            at: chrono::DateTime::from_timestamp(110, 0).unwrap(),
            ..Default::default()
        };
        let data = Snapshot {
            events: vec![
                Event {
                    operation: "b".into(),
                    ..event.clone()
                },
                Event {
                    kind: "work.started".into(),
                    ..event.clone()
                },
                event.clone(),
            ],
            ..Default::default()
        };
        let mut worker = super::Worker::parse(&session("a", 10), "demo").unwrap();
        assert_eq!(route::steps(&worker, "a", &data).len(), 1);
        worker.task_since = 111;
        assert!(route::steps(&worker, "a", &data).is_empty());
    }

    #[test]
    fn sessions_dual_read_unversioned_and_v1_and_refuse_other_schemas() {
        // E-11 consumer pin: the unversioned producer omits `schema`; the
        // versioned document carries "toimija-sessions.v1" with the same
        // field shape. Both read; anything else is a said gap.
        let mut board = Board::default();
        board.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        assert_eq!(board.rows.len(), 1);
        assert!(board.gaps.is_empty());
        let mut versioned = Board::default();
        versioned.ingest(
            "demo",
            &json!({"schema":"toimija-sessions.v1","coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        assert_eq!(versioned.rows.len(), 1);
        assert!(versioned.gaps.is_empty());
        for schema in [json!("toimija-sessions.v2"), json!("other.v1"), Value::Null] {
            let mut refused = Board::default();
            refused.ingest(
                "demo",
                &json!({"schema":schema,"coverage":{"status":"available"},"sessions":[session("a",10)]}),
                false,
            );
            assert!(refused.rows.is_empty(), "{schema}");
            assert!(
                refused.gaps.contains("demo: unsupported sessions schema"),
                "{schema}"
            );
            assert!(refused.partial_scans.contains("demo"), "{schema}");
        }
    }

    #[test]
    fn command_failures_keep_the_primary_error() {
        let failed = output(7, b"", b"permission denied\n");
        let mut board = Board::default();
        board.ingest_sessions_output("demo", &failed);
        assert!(board.partial_scans.contains("demo"));
        let gap = board.gaps.iter().next().unwrap();
        assert!(gap.contains("demo: sessions exited"), "{gap}");
        assert!(gap.contains('7'), "{gap}");
        assert!(gap.contains("permission denied"), "{gap}");
        assert!(super::exit_error("Running tools", &failed).contains("permission denied"));

        let mut malformed = Board::default();
        malformed.ingest_sessions_output("demo", &output(0, b"{not json", b""));
        assert!(malformed.partial_scans.contains("demo"));
        assert!(
            malformed
                .gaps
                .iter()
                .next()
                .unwrap()
                .contains("demo: invalid sessions JSON:")
        );
    }

    #[test]
    fn accepted_session_output_preserves_exact_exit_and_stderr_diagnostics() {
        use std::collections::BTreeSet;

        let valid = serde_json::to_vec(&json!({
            "coverage":{"status":"available"},
            "sessions":[session("a",10)]
        }))
        .unwrap();
        let mut success = Board::default();
        success.ingest_sessions_output("demo", &output(0, &valid, b"collector warning\n"));
        assert_eq!(success.rows.len(), 1);
        assert!(!success.partial_scans.contains("demo"));
        assert_eq!(
            success.gaps,
            BTreeSet::from(["demo: sessions exited exit status: 0: collector warning".to_owned()])
        );

        let mut partial = Board::default();
        partial.ingest_sessions_output("demo", &output(4, &valid, b"collector warning\n"));
        assert_eq!(partial.rows.len(), 1);
        assert!(partial.partial_scans.contains("demo"));
        assert_eq!(
            partial.gaps,
            BTreeSet::from([
                "demo: partial session list".to_owned(),
                "demo: sessions exited exit status: 4: collector warning".to_owned(),
            ])
        );

        let mut malformed = Board::default();
        malformed.ingest_sessions_output("demo", &output(4, b"", b"bad json warning\n"));
        assert!(malformed.rows.is_empty());
        assert!(malformed.partial_scans.contains("demo"));
        assert_eq!(
            malformed.gaps,
            BTreeSet::from([concat!(
                "demo: invalid sessions JSON: EOF while parsing a value at line 1 column 0; ",
                "demo: sessions exited exit status: 4: bad json warning"
            )
            .to_owned()])
        );
    }

    #[test]
    fn unchanged_process_observations_advance_last_seen_until_stop() {
        let mut board = Board::default();
        board.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        let busy = super::ProcessSample::parse("10 1 toimija\n11 10 codex\n12 11 cargo\n");
        super::observe_process_sample(&mut board, None, &busy, 100);
        for now in 101..=103 {
            let previous = board.clone();
            super::observe_process_sample(&mut board, Some(&previous), &busy, now);
        }
        let worker = &board.rows["a"];
        assert_eq!(worker.samples.len(), 1);
        assert_eq!(
            (worker.samples[0].first, worker.samples[0].last),
            (100, 103)
        );

        let previous = board.clone();
        super::observe_process_sample(&mut board, Some(&previous), &busy, 99);
        assert_eq!(board.rows["a"].samples[0].last, 103);

        let stopped = super::ProcessSample::parse("10 1 toimija\n11 10 codex\n");
        let previous = board.clone();
        super::observe_process_sample(&mut board, Some(&previous), &stopped, 104);
        let worker = &board.rows["a"];
        assert!(worker.running.is_none());
        assert_eq!(worker.samples.len(), 1);
        assert_eq!(
            (worker.samples[0].first, worker.samples[0].last),
            (100, 103)
        );
    }

    #[test]
    fn process_failure_recovers_a_nonempty_board_without_stale_diagnostics() {
        let mut board = Board::default();
        board.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        let busy = super::ProcessSample::parse("10 1 toimija\n11 10 codex\n12 11 cargo\n");
        assert!(!super::observe_process_sample(&mut board, None, &busy, 100));
        assert_eq!(board.rows["a"].running, Some(tool("cargo")));

        let error = "Running tools unavailable: ps failed".to_owned();
        assert!(board.fail_process(error.clone()));
        assert!(board.activity_stale);
        assert_eq!(board.process_error.as_deref(), Some(error.as_str()));
        assert!(board.gaps.is_empty());
        assert!(board.has_diagnostics());
        assert_eq!(
            board.diagnostics().collect::<Vec<_>>(),
            [
                error.as_str(),
                "Current tool activity unknown; previous samples are stale."
            ]
        );
        assert!(board.rows["a"].running.is_none());
        let data = Snapshot::default();
        assert!(matches!(
            route::steps(&board.rows["a"], "a", &data).last().copied(),
            Some(route::Step::Tool(_, false))
        ));
        assert!(!board.fail_process(error));

        let previous = board.clone();
        assert!(super::observe_process_sample(
            &mut board,
            Some(&previous),
            &busy,
            101
        ));
        assert!(!board.activity_stale);
        assert!(board.process_error.is_none());
        assert!(!board.has_diagnostics());
        assert!(board.diagnostics().next().is_none());
        assert_eq!(board.rows["a"].running, Some(tool("cargo")));
        assert!(matches!(
            route::steps(&board.rows["a"], "a", &data).last().copied(),
            Some(route::Step::Tool(_, true))
        ));
    }

    #[test]
    fn backward_clock_clamps_new_samples_across_activity_and_task_transitions() {
        let scan = |previous: Option<&Board>,
                    task: &str,
                    started: i64,
                    running: Option<super::Tools>,
                    at: i64| {
            let mut board = Board::default();
            let mut raw = session("a", 10);
            raw["intent"] = json!(task);
            raw["started_at"] = json!(started);
            board.ingest(
                "demo",
                &json!({"coverage":{"status":"available"},"sessions":[raw]}),
                false,
            );
            board.rows.get_mut("a").unwrap().running = running;
            board.observe(previous, at);
            board
        };

        let start = scan(None, "Fix tests", 100, Some(tool("cargo")), 100);
        let extended = scan(Some(&start), "Fix tests", 100, Some(tool("cargo")), 105);
        let stopped = scan(Some(&extended), "Fix tests", 100, None, 104);
        assert_eq!(stopped.rows["a"].samples[0].last, 105);
        let restarted = scan(Some(&stopped), "Fix tests", 100, Some(tool("cargo")), 103);
        assert_eq!(restarted.rows["a"].samples.len(), 2);
        assert_eq!(
            (
                restarted.rows["a"].samples[1].first,
                restarted.rows["a"].samples[1].last
            ),
            (105, 105)
        );
        let changed = scan(Some(&restarted), "Fix tests", 100, Some(tool("rustc")), 102);
        assert_eq!(changed.rows["a"].samples.len(), 3);
        assert_eq!(changed.rows["a"].samples[2].last, 105);

        // Clearing visible samples for a new task must not forget the clock floor.
        let new_task = scan(Some(&changed), "Write docs", 100, None, 101);
        assert!(new_task.rows["a"].samples.is_empty());
        assert_eq!(new_task.rows["a"].sample_floor, 105);
        let task_restart = scan(Some(&new_task), "Write docs", 100, Some(tool("cargo")), 99);
        assert_eq!(
            (
                task_restart.rows["a"].samples[0].first,
                task_restart.rows["a"].samples[0].last
            ),
            (105, 105)
        );
        let session_restart = scan(
            Some(&task_restart),
            "Write docs",
            101,
            Some(tool("rustc")),
            98,
        );
        assert_eq!(
            (
                session_restart.rows["a"].samples[0].first,
                session_restart.rows["a"].samples[0].last
            ),
            (105, 105)
        );

        for board in [&restarted, &changed, &task_restart, &session_restart] {
            let samples = &board.rows["a"].samples;
            assert!(samples.iter().all(|sample| sample.first <= sample.last));
            assert!(samples.windows(2).all(|pair| pair[0].last <= pair[1].first));
        }
    }

    #[test]
    fn stopped_observations_advance_the_floor_before_a_backward_restart() {
        let mut board = Board::default();
        board.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        board.rows.get_mut("a").unwrap().running = Some(tool("cargo"));
        board.observe(None, 100);
        let first = board.rows["a"].samples[0];

        let previous = board.clone();
        board.rows.get_mut("a").unwrap().running = None;
        board.observe(Some(&previous), 110);
        assert_eq!(board.rows["a"].sample_floor, 110);
        assert_eq!(board.rows["a"].samples.len(), 1);
        assert_eq!(board.rows["a"].samples[0].last, 100);

        let previous = board.clone();
        let mut restarted = Board::default();
        restarted.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[session("a",10)]}),
            false,
        );
        restarted.rows.get_mut("a").unwrap().running = Some(tool("cargo"));
        restarted.observe(Some(&previous), 105);
        let samples = &restarted.rows["a"].samples;
        assert_eq!(restarted.rows["a"].sample_floor, 110);
        assert_eq!(samples.len(), 2);
        assert_eq!((samples[1].first, samples[1].last), (110, 110));
        assert_ne!(samples[0].id, samples[1].id);
        assert_eq!(samples[0].id, first.id);
    }

    #[test]
    fn process_sample_parse_bounds_work_on_many_launchers() {
        const LAUNCHERS: u32 = 2_000;
        let mut input = String::new();
        for n in 0..LAUNCHERS {
            let launcher = 1_000 + n * 2;
            input.push_str(&format!(
                "{launcher} 1 toimija\n{} {launcher} codex\n",
                launcher + 1
            ));
        }
        for n in 0..LAUNCHERS {
            input.push_str(&format!("{} 1 unrelated\n", 10_000 + n));
        }

        let rows = (LAUNCHERS * 3) as usize;
        let mut operations = 0;
        let sample = super::ProcessSample::parse_counted(&input, &mut operations);
        assert_eq!(sample.sessions.len(), (LAUNCHERS * 2) as usize);
        assert!(
            operations >= rows,
            "operation counter did not cover the input"
        );
        // The former launcher × whole-table scan needs LAUNCHERS * rows visits.
        // This deterministic bound fails that quadratic shape without timing it.
        assert!(
            operations <= rows * 6,
            "{operations} operations for {rows} rows exceeds the linear bound"
        );
    }

    #[test]
    fn process_sample_ignores_unrelated_changes_and_tracks_tool_ancestry() {
        let baseline = "10 1 toimija\n11 10 codex\n12 11 zsh\n99 1 unrelated\n";
        let sample = super::ProcessSample::parse(baseline);
        let unrelated = super::ProcessSample::parse(&format!("{baseline}100 1 other\n"));
        assert_eq!(sample, unrelated);

        let busy = super::ProcessSample::parse(&format!("{baseline}13 12 cargo\n14 13 rustc\n"));
        assert_ne!(sample, busy);
        assert!(sample.sessions_match(&busy));
        assert!(!sample.activity_match(&busy));
        assert_eq!(busy.activity.len(), 1);
        for program in ["cargo", "rustc"] {
            let step = super::TOOLS
                .iter()
                .position(|tool| tool.0 == program)
                .unwrap();
            assert!(busy.activity[&10].0[step]);
        }
        assert!(!busy.sessions.iter().any(|(pid, _, _)| *pid == 12));
        assert!(!busy.activity.contains_key(&99));

        let exited = super::ProcessSample::parse("11 1 codex\n12 11 zsh\n99 1 unrelated\n");
        assert!(!sample.sessions_match(&exited));
        assert!(sample.activity_match(&exited));
    }
}
