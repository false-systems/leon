use crate::event::{Event, parent};
use crate::local::git_dir;
use rusqlite::{Connection, params};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub events: Vec<Event>,
    // Display only; never part of sync or the on-disk schema.
    pub titles: std::collections::BTreeMap<String, String>,
    pub subjects: crate::context::Subjects,
    pub repos: Vec<String>,
    pub gaps: Vec<String>,
    pub incomplete: BTreeSet<String>,
}

pub(crate) fn toimija_state_dir() -> Option<PathBuf> {
    let path = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    path("TOIMIJA_STATE_DIR")
        .or_else(|| path("XDG_STATE_HOME").map(|p| p.join("toimija")))
        .or_else(|| path("HOME").map(|p| p.join(".local/state/toimija")))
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

    pub(crate) fn scan(&mut self, repo: &str, root: &Path, machine: bool) {
        self.repos.push(repo.into());
        let before = self.gaps.len();
        crate::raw::scan(&mut self.events, &mut self.gaps, repo, root, machine);
        if self.gaps.len() != before {
            self.incomplete.insert(repo.to_owned());
        }
    }

    pub(crate) fn sort_events(&mut self) {
        self.events.sort_by(|a, b| {
            b.at.cmp(&a.at)
                .then(a.repo.cmp(&b.repo))
                .then(a.id.cmp(&b.id))
        });
    }

    pub(crate) fn load_titles(&mut self) {
        let Some(root) = toimija_state_dir() else {
            return;
        };
        let dir = root.join(".toimija/work");
        if [&root, &root.join(".toimija"), &dir]
            .iter()
            .any(|p| !fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        {
            return;
        }
        let ids: BTreeSet<_> = self
            .events
            .iter()
            .map(|e| &e.work)
            .filter(|w| !w.is_empty())
            .collect();
        for id in ids {
            let path = dir.join(id);
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 640) {
                continue;
            }
            let mut title = String::new();
            if fs::File::open(path)
                .and_then(|f| f.take(641).read_to_string(&mut title))
                .is_ok()
                && !title.trim().is_empty()
                && title.chars().count() <= 160
                && !title
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                self.titles.insert(id.clone(), title);
            }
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

#[derive(Clone)]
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

    pub(crate) fn common_roots(&self) -> Vec<PathBuf> {
        self.clones
            .iter()
            .map(|(_, common, _)| common.clone())
            .collect()
    }

    pub(crate) fn knowledge_root(&self) -> &Path {
        &self.knowledge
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
        snapshot.load_titles();
        snapshot.sort_events();
        snapshot
    }
}

pub fn private_dirs() -> Result<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("HOME unavailable")?;
    #[cfg(target_os = "linux")]
    {
        let xdg = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("leon")
        };
        Ok((
            private_dir(xdg("XDG_STATE_HOME", ".local/state"))?,
            xdg("XDG_CONFIG_HOME", ".config"),
        ))
    }
    #[cfg(target_os = "macos")]
    {
        let dir = private_dir(home.join("Library/Application Support/Leon"))?;
        Ok((dir.clone(), dir))
    }
}

fn private_dir(path: PathBuf) -> Result<PathBuf> {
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
    CREATE TABLE IF NOT EXISTS work_key (repo TEXT,id TEXT, work TEXT NOT NULL, PRIMARY KEY(repo,id)) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS by_time ON event(stamp DESC,repo,id);",
    )?;
    Ok(db)
}

// Mirror the selected retained history, never resurrect removed or unreadable
// records. No other workspace's events can participate in this transaction.
pub fn sync(db: &mut Connection, snapshot: &mut Snapshot) -> Result<()> {
    let tx = db.transaction()?;
    let load = |db: &Connection| -> Result<Vec<Event>> {
        let mut query = db.prepare("SELECT event.*,coalesce(work_key.work,'') FROM event LEFT JOIN work_key USING(repo,id) ORDER BY stamp DESC,event.repo,event.id")?;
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
                work: row.get(15)?,
            });
        }
        Ok(events)
    };
    let mut history = load(&tx)?;
    if history != snapshot.events {
        tx.execute("DELETE FROM event", [])?;
        tx.execute("DELETE FROM work_key", [])?;
        {
            let mut insert =
                tx.prepare("INSERT INTO event VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
            let mut work = tx.prepare("INSERT INTO work_key VALUES (?,?,?)")?;
            for e in &snapshot.events {
                if !e.work.is_empty() {
                    work.execute(params![e.repo, e.id, e.work])?;
                }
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
