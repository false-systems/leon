//! Optional workspace coverage belongs to one poll of Now, never to Sources.
use super::*;
use std::{fs, io};

impl Worker {
    // Remember only previously confirmed paths, never old events or status.
    pub(super) fn check_missing(
        &mut self,
        previous: &BTreeSet<PathBuf>,
        gaps: &mut BTreeSet<String>,
    ) {
        for path in previous {
            if self.state == "Unconfirmed" && self.names(path) {
                self.followed.insert(path.clone());
                self.git_partial = true;
            } else if self.follows(path) && self.followed.insert(path.clone()) {
                self.git_partial = true;
                gaps.insert(format!(
                    "{}: workspace checkout unavailable",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
        }
    }

    pub(super) fn follows(&self, repo: &Path) -> bool {
        self.state == "Open" && self.names(repo)
    }

    fn names(&self, repo: &Path) -> bool {
        self.source == "Workspace"
            && self.checkout.as_deref() == repo.parent()
            && self.roots.contains(repo)
    }
}

// A scope can also name an ordinary folder or file. A .git file is not
// a clone to discover: only its registered parent may select a linked tree.
fn candidate(path: &Path) -> io::Result<bool> {
    let dir = fs::symlink_metadata(path)?;
    if !dir.is_dir() {
        return Ok(false);
    }
    let dot = fs::symlink_metadata(path.join(".git"))?;
    if dot.is_file() {
        return Ok(false);
    }
    if !dot.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(true)
}

impl Board {
    fn git_gap(&mut self, path: &Path, repo: &str, reason: &str) {
        for w in self.rows.values_mut().filter(|w| w.follows(path)) {
            w.git_partial = true;
        }
        self.gaps.insert(format!("{}: {reason}", line(repo)));
    }

    pub(super) fn follow(&mut self, root: &Path, paths: &[(String, PathBuf)]) {
        if !root.is_absolute()
            || root.parent().is_none()
            || !root.is_dir()
            || root.canonicalize().as_deref().ok() != Some(root)
        {
            self.gaps
                .insert("Workspace: configured directory unavailable".into());
            return;
        }
        // Never enumerate the workspace or use a marker as Git's working
        // directory. Reconstruct only a single normal name under the opt-in root.
        let names: BTreeSet<_> = self
            .rows
            .values()
            .flat_map(|w| {
                w.roots
                    .iter()
                    .filter(move |p| p.parent() == Some(root) && w.follows(p))
            })
            .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
            .collect();
        let linked: BTreeSet<_> = paths
            .iter()
            .filter(|(_, path)| !path.join(".git").is_dir())
            .filter_map(|(_, path)| crate::local::git_dir(path))
            .collect();
        let mut extra_paths = vec![];
        for repo in names {
            let path = root.join(&repo);
            let dot = path.join(".git");
            if paths.iter().any(|(_, p)| p == &path) || linked.contains(&dot) {
                continue;
            }
            match candidate(&path) {
                Ok(false) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Ok(true)
                    if repo != "Ohjaa home"
                        && !repo.chars().any(char::is_control)
                        && matches!(fs::symlink_metadata(dot.join("commondir")), Err(e) if e.kind()==io::ErrorKind::NotFound)
                        && crate::local::git_dir(&path).as_ref() == Some(&dot) => {}
                _ => {
                    self.git_gap(&path, &repo, "workspace checkout unavailable");
                    continue;
                }
            }
            if paths.iter().any(|(name, _)| name == &repo) {
                self.git_gap(&path, &repo, "ambiguous workspace checkout");
                continue;
            }
            if self.scoped_tips(&repo, &path, true).is_none() {
                self.git_gap(&path, &repo, "checkout activity incomplete");
            }
            self.extra.scan(&repo, &dot, false);
            for w in self.rows.values_mut().filter(|w| w.follows(&path)) {
                w.followed.insert(path.clone());
            }
            extra_paths.push((repo, path));
        }
        self.gaps.extend(self.extra.gaps.iter().cloned());
        self.extra.events.retain(|e| {
            self.rows.get(&e.operation).is_some_and(|w| {
                w.follows(&root.join(&e.repo)) && route::linked(w, &e.operation, e)
            })
        });
        if !self.extra.events.is_empty() {
            self.extra.load_titles();
            self.extra.subjects = Subjects::read(&extra_paths, &self.extra.events);
        }
    }

    // Every Now reader (including copy and keyboard navigation) needs the
    // same ordered records. Only rebuild when either poll changes.
    pub(super) fn live_data<'a>(&'a self, base: &'a Snapshot) -> &'a Snapshot {
        if self.extra.events.is_empty() {
            return base;
        }
        self.combined.get_or_init(|| {
            let mut data = base.clone();
            data.events.extend_from_slice(&self.extra.events);
            data.sort_events();
            data.titles.extend(self.extra.titles.clone());
            data.subjects.extend(&self.extra.subjects);
            data
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Board;
    use serde_json::{Value, json};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn workspace_only_follows_named_open_repos_and_their_own_session_events() {
        let dir = std::env::temp_dir().join(format!("leon-follow-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let root = dir.join("workspace");
        fs::create_dir(&root).unwrap();
        let demo = root.join("demo");
        for path in [
            &demo,
            &root.join("pinned"),
            &dir.join("outside"),
            &root.join("nested/repo"),
        ] {
            fs::create_dir_all(path).unwrap();
            assert!(
                crate::tests::fixture_git(path)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        symlink(dir.join("outside"), root.join("alias")).unwrap();
        fs::create_dir(root.join("redirect")).unwrap();
        symlink(dir.join("outside/.git"), root.join("redirect/.git")).unwrap();
        let events = demo.join(".git/false/occurrences");
        fs::create_dir_all(&events).unwrap();
        for (c, session) in [("a", "101-1"), ("b", "101-2"), ("c", "101-3")] {
            let id = c.repeat(64);
            let raw = json!({
                "id":id,"source":"sykli","type":"check.finished",
                "schema_id":"sdlc.check.finished","schema_version":"1",
                "timestamp":"1970-01-01T00:02:00Z","severity":"info",
                "correlation_keys":[session],
                "data":{"commit":null,"dirty":true,"tree":"d".repeat(40),
                    "run":"e".repeat(64),"outcome":"failed"}
            });
            fs::write(events.join(format!("{id}.json")), raw.to_string()).unwrap();
        }
        let mut a = super::super::tests::session("101-1", 1);
        a["worktree"] = json!(root);
        a["scope"] = json!([
            "demo",
            demo,
            "pinned",
            ".",
            "alias",
            "redirect",
            "nested/repo",
            "../outside",
            dir.join("outside")
        ]);
        let mut b = a.clone();
        b["id"] = json!("101-2");
        b["scope"] = json!([".", "demo/src"]);
        let mut stale = a.clone();
        stale["id"] = json!("101-3");
        stale["liveness"] = json!("stale");
        let poll = |sessions: Value| {
            let mut board = Board::default();
            board.ingest(
                "Workspace",
                &json!({"coverage":{"status":"available"},"sessions":sessions}),
                false,
            );
            board.follow(&root, &[("pinned".into(), root.join("pinned"))]);
            board
        };
        let first = poll(json!([a, b, stale]));
        assert_eq!(first.extra.repos, ["demo"]);
        assert_eq!(first.rows["101-1"].git.len(), 1);
        assert!(
            first.rows["101-1"].git_partial,
            "unsafe .git must make status partial"
        );
        assert!(!first.rows["101-2"].git_partial);
        assert!(first.rows["101-2"].git.is_empty() && first.rows["101-3"].git.is_empty());
        assert_eq!(first.extra.events.len(), 1);
        assert_eq!(first.extra.events[0].operation, "101-1");
        fs::rename(&demo, root.join("moved")).unwrap();
        let mut lost = a.clone();
        lost["scope"] = json!(["demo", "pinned"]);
        let mut second = poll(json!([lost]));
        second.observe(Some(&first), 121);
        assert!(second.rows["101-1"].git_partial);
        assert!(second.extra.events.is_empty());
        let mut third = poll(json!([lost]));
        let mut missed = Board::default();
        missed.ingest("Workspace", &json!({"sessions":[]}), true);
        missed.observe(Some(&second), 122);
        let mut unknown = lost.clone();
        unknown["pid_check"] = json!("unknown");
        let mut uncertain = poll(json!([unknown]));
        uncertain.observe(Some(&missed), 122);
        assert!(uncertain.rows["101-1"].git.is_empty());
        assert!(uncertain.extra.repos.is_empty());
        third.observe(Some(&uncertain), 122);
        assert!(third.rows["101-1"].git_partial);
        lost["scope"] = json!(["pinned"]);
        let mut cleared = poll(json!([lost]));
        cleared.observe(Some(&third), 123);
        assert!(!cleared.rows["101-1"].git_partial);
        let mut view = crate::ui::tests::view();
        view.switch(crate::ui::Tab::Live);
        view.data = crate::store::Snapshot::default();
        view.board = Some(first);
        assert!(view.copy_text().unwrap().contains("failed"));
        assert!(view.route_key("enter"));
        assert!(view.copy_text().unwrap().contains(&"e".repeat(64)));
        assert!(view.route_key("down"));
        assert!(view.copy_text().unwrap().contains("Checks failed"));
        assert!(view.route_key("up"));
        let mut db = crate::store::open(&dir).unwrap();
        crate::store::sync(&mut db, &mut view.data).unwrap();
        assert!(view.data.events.is_empty());
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        let mut saved = view.board.as_ref().unwrap().extra.events[0].clone();
        saved.at = chrono::DateTime::from_timestamp(125, 0).unwrap();
        saved.repo = "pinned".into();
        saved.run = "f".repeat(64);
        view.refresh(crate::store::Snapshot {
            events: vec![saved],
            ..Default::default()
        });
        assert_eq!(
            view.board.as_ref().unwrap().live_data(&view.data).events[0].repo,
            "pinned"
        );
        assert!(view.copy_text().unwrap().contains(&"e".repeat(64)));
        let mut next = poll(json!([b, stale]));
        next.observe(view.board.as_ref(), 126);
        assert!(next.extra.repos.is_empty() && next.extra.events.is_empty());
        view.board = Some(next);
        assert!(view.copy_text().is_none());
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }
}
