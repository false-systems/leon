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
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Default, Clone)]
pub(super) struct Board {
    extra: Snapshot,
    pub(super) combined: std::cell::OnceCell<Snapshot>,
    rows: BTreeMap<String, Worker>,
    gaps: BTreeSet<String>,
    // Missing during an incomplete scan is not evidence that a session ended.
    // Keep the task boundary and expected repo paths; never render these sessions.
    missing: BTreeMap<String, Boundary>,
    partial_scans: BTreeSet<String>,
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
    let mut table = BTreeMap::new();
    for line in processes.lines() {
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

impl ProcessSample {
    fn parse(processes: &str) -> Self {
        let processes = process_table(processes);
        let mut relevant = BTreeSet::new();
        for (pid, (_, name)) in &processes {
            if name == "toimija" {
                relevant.insert(*pid);
                for (child, (parent, _)) in &processes {
                    if parent == pid {
                        relevant.insert(*child);
                    }
                }
            }
        }
        let sessions = relevant
            .into_iter()
            .filter_map(|pid| {
                let (parent, name) = processes.get(&pid)?;
                Some((pid, *parent, name.clone()))
            })
            .collect();
        let activity = tool_activity(&processes);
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

fn tool_activity(processes: &BTreeMap<u32, (u32, String)>) -> BTreeMap<u32, Tools> {
    let mut activity = BTreeMap::new();
    for (pid, (_, name)) in processes {
        let Some(step) = TOOLS.iter().position(|tool| tool.0 == name.as_str()) else {
            continue;
        };
        let mut current = *pid;
        for _ in 0..32 {
            let Some((parent, process_name)) = processes.get(&current) else {
                break;
            };
            if process_name == "toimija" {
                activity.entry(current).or_insert_with(Tools::default).0[step] = true;
                break;
            }
            current = *parent;
        }
    }
    activity
}

pub(super) fn process_sample() -> std::io::Result<ProcessSample> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!("ps exited {}", out.status)));
    }
    Ok(ProcessSample::parse(&String::from_utf8_lossy(&out.stdout)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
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
                        s.last = now;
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
                worker.samples.push(Sample {
                    first: now,
                    last: now,
                    tools: tool,
                });
                if worker.samples.len() > route::LIMIT + 1 {
                    worker.samples.remove(0);
                }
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

    pub(super) fn extend_gaps(&mut self, gaps: impl IntoIterator<Item = String>) {
        self.gaps.extend(gaps);
    }

    pub(super) fn read(paths: &[(String, PathBuf)], workspace: Option<&Path>) -> Self {
        let mut board = Self::default();
        let outside = ("Workspace".to_owned(), PathBuf::from("/"));
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (repo, path) in std::iter::once(&outside).chain(paths) {
                let repo = repo.clone();
                let path = path.clone();
                handles.push((
                    repo,
                    scope.spawn(move || {
                        let mut cmd = crate::local::local("toimija", &path);
                        cmd.args(["sessions", "--json"]);
                        if path == Path::new("/") {
                            cmd.arg("--outside-repos");
                        }
                        cmd.output_bounded()
                    }),
                ));
            }
            // Join in declaration order: the first source still wins a duplicate
            // session, even though the read-only commands run concurrently.
            for (repo, handle) in handles {
                match handle.join() {
                    Ok(Ok(out))
                        if matches!(out.status.code(), Some(0 | 4))
                            && let Ok(v) = serde_json::from_slice(&out.stdout) =>
                    {
                        board.ingest(&repo, &v, !out.status.success());
                    }
                    _ => {
                        board.partial_scans.insert(repo.clone());
                        board.gaps.insert(format!("{repo}: sessions unavailable"));
                    }
                }
            }
            let ps_handle = scope.spawn(|| {
                std::process::Command::new("/bin/ps")
                    .args(["-axo", "pid=,ppid=,comm="])
                    .output_bounded()
            });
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
            let ps = ps_handle.join();
            if !board.rows.is_empty() {
                match ps {
                    Ok(Ok(out)) if out.status.success() => {
                        board.running(&String::from_utf8_lossy(&out.stdout));
                    }
                    _ => {
                        board.gaps.insert("Running tools unavailable".into());
                    }
                }
            }
        });
        board
    }

    fn apply_activity(&mut self, activity: &BTreeMap<u32, Tools>) {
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
            let empty = if board.gaps.is_empty() {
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
        for gap in &board.gaps {
            list = list.child(div().py_2().child(label(gap.clone(), RUST)));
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
    use super::{Board, Event, Path, Snapshot, Value, route};
    use serde_json::json;

    fn tool(program: &str) -> super::Tools {
        super::Tools(super::TOOLS.map(|t| t.0 == program))
    }

    pub(super) fn session(id: &str, pid: u32) -> Value {
        json!({"agent":["/bin/codex","--model","example-v1","private prompt"],
            "id":id,"started_at":100,"pid":pid,"worktree":"/work","scope":["project"],
            "intent":"Fix tests","pid_check":"alive","liveness":"active"})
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
