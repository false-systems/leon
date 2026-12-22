use crate::event::{Event, parent};
use rusqlite::{Connection, params};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub events: Vec<Event>,
    // Display only; never part of sync or the on-disk schema.
    pub subjects: crate::context::Subjects,
    pub repos: Vec<String>,
    pub gaps: Vec<String>,
    pub incomplete: BTreeSet<String>,
}

impl Snapshot {
    pub fn can_reuse_titles(&self, events: &[Event], age: std::time::Duration) -> bool {
        self.events == events
            && (age < std::time::Duration::from_secs(30)
                || events
                    .iter()
                    .all(|e| e.commit.is_empty() || self.subjects.get(e).is_some()))
    }

    fn gap(&mut self, repo: &str, msg: &str) {
        self.incomplete.insert(repo.to_string());
        self.gaps.push(format!("{repo}: {msg}"));
    }

    fn scan(&mut self, repo: &str, root: &Path, machine: bool) {
        self.repos.push(repo.into());
        let mut dir = root.to_owned();
        if !machine {
            dir.push("false");
        }
        for path in [&dir, &dir.join("occurrences")] {
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return,
                _ => return self.gap(repo, "Cannot read event directory safely"),
            }
        }
        let Ok(entries) = fs::read_dir(dir.join("occurrences")) else {
            return self.gap(repo, "Cannot list events");
        };
        let mut missed = 0;
        let mut count = 0;
        for entry in entries {
            let Ok(entry) = entry else {
                missed += 1;
                continue;
            };
            let path = entry.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            count += 1;
            if count > 200 {
                self.gap(repo, "More than 200 event files; read truncated");
                break;
            }
            let read = || {
                if !entry.file_type().ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                fs::File::open(&path)
                    .ok()?
                    .take(65537)
                    .read_to_end(&mut bytes)
                    .ok()?;
                if bytes.len() > 65536 {
                    return None;
                }
                let v = serde_json::from_slice(&bytes).ok()?;
                let e = Event::parse(repo, machine, &v)?;
                (path.file_stem()?.to_str()? == e.id).then_some(e)
            };
            match read() {
                Some(e) => self.events.push(e),
                None => missed += 1,
            }
        }
        if missed > 0 {
            self.gap(repo, &format!("{missed} unreadable or invalid event(s)"));
        }
    }

    pub fn history_start(&self, cutoff: Option<chrono::DateTime<chrono::Utc>>) -> usize {
        cutoff.map_or(0, |t| self.events.partition_point(|e| e.at > t))
    }

    fn link_gap(&self, e: &Event, history: &[Event]) -> bool {
        let expected = !e.parent.is_empty()
            || (e.kind == "session.traced"
                && (!e.run.is_empty() || !e.operation.is_empty() || !e.detail.is_empty()));
        expected && (self.incomplete.contains(&e.repo) || parent(e, history).is_none())
    }

    pub fn partial_links(&self, repo: &str, cutoff: Option<chrono::DateTime<chrono::Utc>>) -> bool {
        let history = &self.events[self.history_start(cutoff)..];
        self.incomplete.contains(repo)
            || history
                .iter()
                .any(|e| e.repo == repo && self.link_gap(e, history))
    }

    pub fn warnings(&self, cutoff: Option<chrono::DateTime<chrono::Utc>>) -> Vec<String> {
        let mut gaps = self.gaps.clone();
        let history = &self.events[self.history_start(cutoff)..];
        for e in history {
            if self.link_gap(e, history) {
                gaps.push(format!(
                    "{} · {} UTC: {} link unavailable",
                    e.repo,
                    e.at.format("%m-%d %H:%M:%S"),
                    e.kind
                ));
            }
        }
        gaps
    }
}

pub struct Sources {
    clones: Vec<(String, PathBuf, PathBuf)>,
    missing: Vec<String>,
    knowledge: PathBuf,
}

impl Sources {
    pub fn new(paths: Vec<PathBuf>, knowledge: PathBuf) -> Self {
        let mut roots = HashSet::new();
        let mut names = HashSet::from(["Ohjaa home".to_owned()]);
        let mut sources = Self {
            clones: vec![],
            missing: vec![],
            knowledge,
        };
        for path in paths {
            let path = path.canonicalize().unwrap_or(path);
            let label = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let mut repo = label.to_string();
            let mut suffix = 1;
            while !names.insert(repo.clone()) {
                suffix += 1;
                repo = format!("{label} ({suffix})");
            }
            let Some(common) = git_dir(&path) else {
                sources.missing.push(repo);
                continue;
            };
            if roots.insert(common.clone()) {
                sources.clones.push((repo, common, path));
            }
        }
        sources
    }

    pub fn checkouts(&self) -> Vec<(String, PathBuf)> {
        self.clones
            .iter()
            .map(|(name, _, path)| (name.clone(), path.clone()))
            .collect()
    }

    pub fn read(&self) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for name in &self.missing {
            snapshot.gap(name, "Not a readable Git checkout; reopen after fixing");
        }
        for (name, root, _) in &self.clones {
            if fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
                snapshot.scan(name, root, false);
            } else {
                snapshot.gap(name, "Git directory unavailable");
            }
        }
        snapshot.scan("Ohjaa home", &self.knowledge, true);
        snapshot.events.sort_by(|a, b| {
            b.at.cmp(&a.at)
                .then(a.repo.cmp(&b.repo))
                .then(a.id.cmp(&b.id))
        });
        snapshot
    }
}

fn git_dir(path: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\n')?);
    if !path.is_absolute() || !fs::symlink_metadata(&path).ok()?.is_dir() {
        return None;
    }
    path.canonicalize().ok()
}

pub fn private_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .ok_or("HOME unavailable")?;
    let path = PathBuf::from(home).join("Library/Application Support/Leon");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err("Expected private Leon folder".into());
    }
    Ok(path)
}

pub fn open(dir: &Path) -> Result<Connection> {
    let path = dir.join("events.sqlite3");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => (),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&path)?.is_file() => {}
        Err(e) => return Err(e.into()),
    }
    let db = Connection::open(path)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS event (
        repo TEXT, id TEXT, stamp TEXT, source TEXT, kind TEXT, status TEXT, parent TEXT,
        operation TEXT, session TEXT, agent TEXT, commit_id TEXT, tree TEXT, run TEXT,
        topic TEXT, detail TEXT, PRIMARY KEY(repo,id)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS by_time ON event(stamp DESC,repo,id);",
    )?;
    Ok(db)
}

// Mirror the selected retained history, never resurrect removed or unreadable
// records. No other workspace's events can participate in this transaction.
pub fn sync(db: &mut Connection, snapshot: &mut Snapshot) -> Result<()> {
    let tx = db.transaction()?;
    let load = |db: &Connection| -> Result<Vec<Event>> {
        let mut query = db.prepare("SELECT * FROM event ORDER BY stamp DESC,repo,id")?;
        let mut rows = query.query([])?;
        let mut events = vec![];
        while let Some(row) = rows.next()? {
            events.push(Event {
                repo: row.get(0)?,
                id: row.get(1)?,
                at: row.get::<_, String>(2)?.parse()?,
                source: row.get(3)?,
                kind: row.get(4)?,
                status: row.get(5)?,
                parent: row.get(6)?,
                operation: row.get(7)?,
                session: row.get(8)?,
                agent: row.get(9)?,
                commit: row.get(10)?,
                tree: row.get(11)?,
                run: row.get(12)?,
                topic: row.get(13)?,
                detail: row.get(14)?,
            });
        }
        Ok(events)
    };
    let mut history = load(&tx)?;
    if history != snapshot.events {
        tx.execute("DELETE FROM event", [])?;
        {
            let mut insert =
                tx.prepare("INSERT INTO event VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
            for e in &snapshot.events {
                insert.execute(params![
                    e.repo,
                    e.id,
                    e.at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                    e.source,
                    e.kind,
                    e.status,
                    e.parent,
                    e.operation,
                    e.session,
                    e.agent,
                    e.commit,
                    e.tree,
                    e.run,
                    e.topic,
                    e.detail
                ])?;
            }
        }
        history = load(&tx)?;
    }
    tx.commit()?;
    snapshot.events = history;
    Ok(())
}
