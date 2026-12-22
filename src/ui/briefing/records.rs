use crate::{brief::Change, event::Event, store::Snapshot};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum At {
    Commit,
    Tip,
    Files,
    Work,
}

impl At {
    pub fn label(self, event: &Event, tree: &str) -> &'static str {
        match (self, event.tree.as_str()) {
            (Self::Work, "") => "same work",
            (Self::Work, t) if t == tree => "same work · same files",
            (Self::Work, _) => "same work · other files",
            (Self::Files, _) => "same files",
            (Self::Commit, "") => "commit",
            (Self::Tip, "") => "branch tip",
            (Self::Commit, t) if t == tree => "commit · same files",
            (Self::Tip, t) if t == tree => "branch tip · same files",
            (Self::Commit, _) => "commit · different files",
            (Self::Tip, _) => "branch tip · different files",
        }
    }
}

pub(super) struct Records<'a> {
    pub rows: Vec<(&'a Event, At)>,
    pub partial: bool,
    pub tree: &'a str,
}

impl<'a> Records<'a> {
    pub fn read(data: &'a Snapshot, repo: &str, change: &'a Change) -> Self {
        let mut rows = vec![];
        for e in data.events.iter().filter(|e| e.repo == repo) {
            let at = if !e.commit.is_empty() && e.commit == change.id {
                At::Commit
            } else if !e.commit.is_empty() && change.merged_tip.as_ref() == Some(&e.commit) {
                At::Tip
            } else if !e.tree.is_empty() && e.tree == change.tree {
                At::Files
            } else {
                continue;
            };
            rows.push((e, at));
        }
        Self {
            rows,
            partial: data.incomplete.contains(repo),
            tree: &change.tree,
        }
    }

    pub fn for_work(data: &'a Snapshot, repo: &str, id: &str, change: Option<&'a Change>) -> Self {
        let rows: Vec<_> = data
            .events
            .iter()
            .filter(|e| e.repo == repo && e.work == id)
            .map(|e| (e, At::Work))
            .collect();
        let tree = change
            .map(|c| c.tree.as_str())
            .or_else(|| {
                let latest = rows
                    .iter()
                    .map(|(e, _)| *e)
                    .find(|e| e.kind != "work.started")?;
                if latest.tree.is_empty() {
                    return None;
                }
                (!rows
                    .iter()
                    .any(|(e, _)| e.at == latest.at && !e.tree.is_empty() && latest.tree != e.tree))
                .then_some(latest.tree.as_str())
            })
            .unwrap_or("");
        Self {
            rows,
            tree,
            partial: data.incomplete.contains(repo),
        }
    }

    pub fn primary(&self) -> Option<&'a Event> {
        self.rows.iter().min_by_key(|(_, at)| *at).map(|(e, _)| *e)
    }

    // Only the same tree counts. A merge can change the reviewed branch tip.
    pub fn result(&self, kind: &str) -> &'static str {
        if self.partial {
            return "Partial";
        }
        let mut result = None;
        for (e, _) in &self.rows {
            if e.kind != kind || e.tree.is_empty() || e.tree != self.tree {
                continue;
            }
            let label = match e.status.as_str() {
                "passed" => "Passed",
                "cached" => "Cached",
                "failed" => "Failed",
                "partial" => "Partial",
                "blocked" => "Blocked",
                "errored" => "Error",
                "fine" => "Clean",
                "look" => "Flagged",
                "blocking" => "Blocking",
                _ => "Unknown",
            };
            result = match (result, label) {
                (Some("Passed"), "Cached") | (Some("Cached"), "Passed") => Some("Passed"),
                (Some(prev), _) if prev != label => return "Mixed",
                _ => Some(label),
            };
        }
        result.unwrap_or("—")
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Event, Records, Snapshot};

    #[test]
    fn precommit_checks_match_only_the_same_checkout_and_files() {
        let mut data = Snapshot::default();
        let mut c = Change {
            id: "merge".into(),
            tree: "tree".into(),
            merged_tip: Some("tip".into()),
            merge_ref: None,
            subject: String::new(),
            stamp: String::new(),
        };
        let check = Event {
            repo: "a".into(),
            tree: "tree".into(),
            kind: "check.finished".into(),
            status: "passed".into(),
            ..Default::default()
        };
        data.events.push(Event {
            repo: "b".into(),
            ..check.clone()
        });
        data.events.push(check.clone());
        let r = Records::read(&data, "a", &c);
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.result("check.finished"), "Passed");
        assert_eq!(r.primary(), Some(&check));

        data.events.push(Event {
            kind: "review.verdict".into(),
            commit: "tip".into(),
            tree: "different".into(),
            status: "fine".into(),
            ..check.clone()
        });
        let r = Records::read(&data, "a", &c);
        assert_eq!(r.primary().unwrap().commit, "tip");
        let (e, at) = r.rows[1];
        assert_eq!(at.label(e, r.tree), "branch tip · different files");
        assert_eq!(r.result("review.verdict"), "—");
        data.events.push(Event {
            status: "cached".into(),
            ..check.clone()
        });
        assert_eq!(
            Records::read(&data, "a", &c).result("check.finished"),
            "Passed"
        );
        data.events.push(Event {
            status: "failed".into(),
            ..check
        });
        assert_eq!(
            Records::read(&data, "a", &c).result("check.finished"),
            "Mixed"
        );
        data.incomplete.insert("a".into());
        assert_eq!(
            Records::read(&data, "a", &c).result("check.finished"),
            "Partial"
        );
        c.tree.clear();
        data.events.push(Event {
            repo: "a".into(),
            ..Default::default()
        });
        assert_eq!(Records::read(&data, "a", &c).rows.len(), 1);
    }
}
