//! A point-in-time local reading. Never turn old occurrence flags into pending decisions.
use crate::local::local;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Brief {
    pub repos: Vec<Repo>,
    pub decisions: Vec<(String, String)>,
    pub blocked: Vec<String>,
    pub other: Vec<String>,
    pub warnings: Vec<String>,
    pub stamp: String,
}

#[derive(Default)]
pub struct Repo {
    pub status_known: bool,
    pub name: String,
    pub branch: String,
    pub proof: String,
    pub review: String,
    pub approval: String,
    pub ahead: Option<u64>,
    pub changes: Vec<Change>,
}

pub struct Change {
    pub stamp: String,
    pub id: String,
    pub tree: String,
    pub subject: String,
    pub merged_tip: Option<String>,
    pub merge_ref: Option<String>,
}

impl Change {
    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.splitn(5, '\0');
        let time = chrono::DateTime::from_timestamp(parts.next()?.parse().ok()?, 0)?;
        let id = parts.next()?.to_owned();
        let tree = parts.next()?.to_owned();
        let merged_tip = parts.next()?.split_whitespace().nth(1).map(str::to_owned);
        let subject = parts.next()?;
        // GitHub's default subject is a remote ref. Show its PR and topic instead.
        let mut change = Self {
            stamp: time.format("%d %b  %H:%M").to_string(),
            id,
            tree,
            merged_tip,
            merge_ref: None,
            subject: if subject.is_empty() {
                "Untitled commit".into()
            } else {
                subject.chars().take(200).collect()
            },
        };
        if change.merged_tip.is_some()
            && let Some((number, source)) = subject
                .strip_prefix("Merge pull request #")
                .and_then(|s| s.split_once(" from "))
            && let Ok(number) = number.parse::<u64>()
            && !source.chars().any(char::is_whitespace)
            && let Some((owner, topic)) = source.split_once('/')
            && !owner.is_empty()
            && !topic.is_empty()
        {
            change.merge_ref = Some(source.to_owned());
            change.subject = format!("#{number} · {}", topic.replace(['-', '_', '/'], " "))
                .chars()
                .take(200)
                .collect();
        }
        (!change.tree.is_empty()).then_some(change)
    }
}

impl Brief {
    pub fn read(paths: &[(String, PathBuf)]) -> Self {
        let mut brief = Self::default();
        for (name, path) in paths {
            let mut repo = Repo {
                name: name.clone(),
                ..Repo::default()
            };
            let before = brief.warnings.len();
            let report = brief.json(
                path,
                name,
                "sykli",
                &["status", "--json"],
                "sykli-branch-status.v1",
            );
            let history = local("git", path)
                .args([
                    "--no-replace-objects",
                    "log",
                    "--no-patch",
                    "--no-notes",
                    "--no-show-signature",
                    "--first-parent",
                    "-3",
                    "--format=%ct%x00%H%x00%T%x00%P%x00%s",
                    "HEAD",
                    "--",
                ])
                .output();
            if let Ok(out) = history
                && out.status.success()
            {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some(change) = Change::parse(line) {
                        repo.changes.push(change);
                    } else {
                        brief.warnings.push(format!("{name}: unreadable Git entry"));
                    }
                }
            }
            if repo.changes.is_empty() {
                brief
                    .warnings
                    .push(format!("{name}: recent Git history unavailable"));
            }
            if let Some(report) = report {
                brief.status(&mut repo, &report);
                repo.status_known &= before == brief.warnings.len();
            }
            brief.repos.push(repo);
        }
        if paths.is_empty() {
            brief
                .warnings
                .push("No readable checkout. Branch status unavailable.".into());
        }
        // The waiting list belongs to the machine, not any one worktree.
        if let Some(report) = brief.json(
            Path::new("/"),
            "Ohjaa",
            "ohjaa",
            &["review", "--list", "--json"],
            "ohjaa-pending.v1",
        ) {
            brief.pending(&report);
        }
        let at = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
        brief.stamp = at.format("%Y-%m-%d  %H:%M:%S UTC").to_string();
        brief
    }

    fn json(
        &mut self,
        path: &Path,
        source: &str,
        tool: &str,
        args: &[&str],
        schema: &str,
    ) -> Option<Value> {
        let out = match local(tool, path).args(args).output() {
            Err(err) => {
                self.warnings
                    .push(format!("{source}: cannot run {tool}: {err}"));
                return None;
            }
            Ok(out) => out,
        };
        self.warnings.extend(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .map(|s| format!("{source}: {s}")),
        );
        if !out.status.success() {
            self.warnings
                .push(format!("{source}: {tool} returned {}", out.status));
            if out.status.code() != Some(4) {
                return None;
            }
        }
        let doc = serde_json::from_slice::<Value>(&out.stdout)
            .ok()
            .filter(|v| v["schema"] == schema);
        if doc.is_none() {
            self.warnings
                .push(format!("{source}: cannot read {tool} report"));
        }
        doc
    }

    fn notices(&mut self, source: &str, rows: &Value) {
        if let Some(items) = rows.as_array() {
            self.warnings.extend(
                items
                    .iter()
                    .map(|s| format!("{source}: {}", s.as_str().unwrap_or("unreadable warning"))),
            );
        } else {
            self.warnings
                .push(format!("{source}: warning list unavailable"));
        }
    }

    fn pending(&mut self, doc: &Value) {
        self.notices("Ohjaa", &doc["unreadable"]);
        let Some(rows) = doc["waiting"].as_array() else {
            self.warnings.push("Ohjaa: waiting list unavailable".into());
            return;
        };
        for row in rows {
            let (Some(kind), Some(id), Some(scope), Some(title)) = (
                row["kind"].as_str(),
                row["id"].as_str(),
                row["scope"].as_str(),
                row["title"].as_str(),
            ) else {
                self.warnings.push("Ohjaa: unreadable proposal".into());
                continue;
            };
            let place = row["repo"]
                .as_str()
                .and_then(|s| Path::new(s).file_name()?.to_str())
                .unwrap_or(scope);
            self.decisions
                .push((format!("{place}  /  {kind}  /  {id}"), title.to_owned()));
        }
    }

    fn status(&mut self, repo: &mut Repo, doc: &Value) {
        let name = &repo.name;
        let warnings_before = self.warnings.len();
        self.notices(name, &doc["warnings"]);
        let Some(rows) = doc["branches"].as_array() else {
            self.warnings.push(format!("{name}: no branch report"));
            return;
        };
        for row in rows {
            let (Some(branch), Some(current), Some(commit)) = (
                row["branch"].as_str(),
                row["current"].as_bool(),
                row["commit"].as_str(),
            ) else {
                self.warnings.push(format!("{name}: unreadable branch"));
                continue;
            };
            let proof = row["proof"].as_str().unwrap_or("unknown");
            let review = row["review"].as_str().unwrap_or("unknown");
            let approval = row["land"]["approval"].as_str().unwrap_or("unknown");
            let label = format!("{name} / {branch}");
            if current {
                if repo.changes.first().is_none_or(|head| head.id != commit) {
                    self.warnings.push(format!(
                        "{name}: cannot confirm the checked-out revision. Refresh again."
                    ));
                    continue;
                }
                repo.branch = branch.into();
                repo.proof = proof.into();
            }
            let distance = row["ahead"].as_u64().zip(row["behind"].as_u64());
            if current {
                repo.ahead = distance.map(|(ahead, _)| ahead);
                if matches!(distance, Some((1.., 0))) {
                    repo.review = match (review, row["land"]["needs"]["review"].as_bool()) {
                        ("none" | "stale" | "no-evidence", Some(true)) => "needed",
                        ("none" | "stale" | "no-evidence", Some(false)) => "not-needed",
                        _ => review,
                    }
                    .into();
                    repo.approval = approval.into();
                } else if distance == Some((0, 0)) {
                    repo.review = "at-base".into();
                    repo.approval = "at-base".into();
                }
                if review == "blocking" {
                    repo.review = review.into();
                }
            }
            if distance.is_none() {
                self.warnings
                    .push(format!("{label}: distance to base unknown"));
            };
            if !current && matches!(distance, Some((0, _))) {
                continue;
            }
            let mut reasons = Vec::new();
            if let Some((_, behind)) = distance
                && behind > 0
            {
                reasons.push(format!("{behind} commits behind the fetched base"));
            }
            match proof {
                "failed" => reasons.push("checks failed".into()),
                "conflict" => reasons.push("check results conflict".into()),
                "none" => reasons.push("no proof for this commit".into()),
                "pending" => reasons.push("checks pending".into()),
                "proven" => (),
                _ => self.warnings.push(format!("{label}: proof unavailable")),
            }
            if review == "blocking" {
                reasons.push("blocking review".into());
            }
            if matches!(distance, Some((1.., 0))) {
                let required = row["land"]["needs"]["review"].as_bool();
                if required.is_none() {
                    self.warnings
                        .push(format!("{label}: review requirement unknown"));
                }
                match review {
                    "blocking" => (),
                    "none" | "stale" | "no-evidence" if required == Some(true) => {
                        reasons.push("needs a current review".into())
                    }
                    "fine" | "overruled" | "look" | "none" | "stale" | "no-evidence" => (),
                    _ => self.warnings.push(format!("{label}: review unavailable")),
                }
                match approval {
                    "needed" | "stale" => {
                        let why = if approval == "stale" {
                            "The previous approval is stale"
                        } else {
                            "Personal approval required"
                        };
                        self.decisions.push((
                            format!("{label}  /  Sykli"),
                            format!(
                                "{why} for {}. Inspect this revision with sykli status.",
                                commit.get(..8).unwrap_or(commit)
                            ),
                        ));
                        reasons.push("waiting for approval".into());
                    }
                    "not-needed" | "approved" => (),
                    _ => self
                        .warnings
                        .push(format!("{label}: approval status unknown")),
                }
            }
            if current {
                repo.status_known = self.warnings.len() == warnings_before;
            }
            if !reasons.is_empty() {
                let list = if current {
                    &mut self.blocked
                } else {
                    &mut self.other
                };
                list.push(format!("{label}: {}", reasons.join(" · ")));
            }
        }
        if repo.branch.is_empty() {
            self.warnings
                .push(format!("{name}: no checked-out branch reported"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_real_merge_retains_the_exact_source_ref() {
        let subject = "Merge pull request #15 from org/fix/app-a";
        let single = Change::parse(&format!("1\0commit\0tree\0a\0{subject}")).unwrap();
        let merge = Change::parse(&format!("1\0commit\0tree\0a b\0{subject}")).unwrap();
        assert_eq!(single.tree, "tree");
        assert_eq!(merge.merged_tip.as_deref(), Some("b"));
        assert!(single.merge_ref.is_none());
        assert_eq!(merge.merge_ref.as_deref(), Some("org/fix/app-a"));
    }

    fn checkout(id: &str) -> Repo {
        Repo {
            changes: vec![Change::parse(&format!("1\0{id}\0tree\0\0title")).unwrap()],
            ..Default::default()
        }
    }

    #[test]
    fn no_checkout_or_partial_report_cannot_claim_clear_status() {
        let mut b = Brief::default();
        let mut repo = Repo::default();
        let mut report = json!({"warnings":[],"branches":[
            {"current":true,"branch":"topic","commit":"abc","proof":"failed","review":"blocking","ahead":1,"behind":0,
             "land":{"approval":"needed","needs":{"review":true}}}
        ]});
        b.status(&mut repo, &report);
        assert!(b.decisions.is_empty() && b.blocked.is_empty());
        repo.changes
            .push(Change::parse("1\0abc\0tree\0\0title").unwrap());
        report["warnings"] = json!(["could not inspect part of this checkout"]);
        b.status(&mut repo, &report);
        assert!(!repo.status_known);
        assert_eq!(b.decisions.len(), 1);
    }

    #[test]
    fn proven_does_not_replace_an_unknown_base() {
        let mut b = Brief::default();
        let mut repo = checkout("aaa");
        b.status(&mut repo, &json!({"warnings":[],"branches":[
            {"current":true,"branch":"topic","commit":"aaa","proof":"proven","review":"none","ahead":null,"behind":null}
        ]}));
        assert!(!repo.status_known);
        assert!(b.decisions.is_empty());
        assert!(!b.warnings.is_empty());
    }

    #[test]
    fn blocking_review_survives_unknown_distance() {
        let mut b = Brief::default();
        b.status(&mut checkout("aaa"), &json!({"warnings":[],"branches":[
            {"current":true,"branch":"topic","commit":"aaa","proof":"proven","review":"blocking"}
        ]}));
        assert!(b.blocked.iter().any(|s| s.contains("blocking review")));
    }

    #[test]
    fn changed_checkout_discards_the_old_decision_and_blocker() {
        let mut b = Brief::default();
        let mut repo = Repo {
            changes: vec![Change::parse("1\0new\0tree\0\0change").unwrap()],
            ..Default::default()
        };
        b.status(&mut repo, &json!({"warnings":[],"branches":[
            {"current":true,"branch":"topic","commit":"old","proof":"failed","review":"blocking","ahead":1,"behind":0,
             "land":{"approval":"needed","needs":{"review":true}}}
        ]}));
        assert!(b.blocked.is_empty() && b.decisions.is_empty());
        assert!(repo.proof.is_empty() && !b.warnings.is_empty());
        assert!(repo.review.is_empty() && repo.approval.is_empty());
    }

    #[test]
    fn current_work_and_other_branches_stay_separate() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            ..checkout("1234567890")
        };
        let active = json!({"branch":"feature","current":true,"commit":"1234567890","proof":"proven",
            "review":"look","ahead":1,"behind":0,"land":{"approval":"needed","needs":{"review":true}}});
        let older = json!({"branch":"old","current":false,"commit":"aaa","proof":"failed",
            "review":"none","ahead":2,"behind":3,"land":{"approval":"behind"}});
        b.status(&mut repo, &json!({"warnings":[],"branches":[older,active]}));
        assert_eq!((&*repo.review, &*repo.approval), ("look", "needed"));
        assert_eq!(b.decisions.len(), 1);
        assert!(b.decisions[0].0.contains("feature"));
        assert_eq!(b.blocked.len(), 1);
        assert!(!b.blocked[0].contains("blocking review"));
        assert!(b.other[0].contains("old"));
        assert!(b.warnings.is_empty());
    }

    #[test]
    fn incomplete_reports_do_not_erase_real_failures_or_pending_items() {
        let mut b = Brief::default();
        b.status(&mut checkout("bbb"),&json!({"warnings":["missing base"],"branches":[
            {"current":true,"branch":"dev","commit":"bbb","proof":"failed","ahead":null,"behind":null}
        ]}));
        b.pending(&json!({"waiting":[{},{"id":"rule","scope":"mine","title":"Test rule","kind":"decision"}],
            "unreadable":["missing proposal"]}));
        assert!(b.blocked[0].contains("checks failed"));
        assert_eq!(b.decisions[0].1, "Test rule");
        assert!(b.warnings.iter().any(|w| w.contains("missing proposal")));
        assert!(b.warnings.iter().any(|w| w.contains("missing base")));
    }
}
