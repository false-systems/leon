//! A point-in-time local reading. Never turn old occurrence flags into pending decisions.
use crate::context::local;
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
    pub name: String,
    pub branch: String,
    pub proof: String,
    pub commit: String,
    pub changes: Vec<Change>,
}

pub struct Change {
    pub stamp: String,
    pub id: String,
    pub subject: String,
    pub merged_tip: Option<String>,
}

impl Change {
    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.splitn(4, '\0');
        let time = chrono::DateTime::from_timestamp(parts.next()?.parse().ok()?, 0)?;
        let id = parts.next()?.to_owned();
        let merged_tip = parts.next()?.split_whitespace().nth(1).map(str::to_owned);
        let subject = parts.next()?;
        // GitHub's default subject is a remote ref. Show its PR and topic instead.
        let title = subject
            .strip_prefix("Merge pull request #")
            .and_then(|s| s.split_once(" from "))
            .and_then(|(number, branch)| {
                let (_, topic) = branch.split_once('/')?;
                Some(format!(
                    "#{} · {}",
                    number.parse::<u64>().ok()?,
                    topic.replace(['-', '_', '/'], " ")
                ))
            })
            .unwrap_or_else(|| subject.to_owned());
        Some(Self {
            stamp: time.format("%d %b  %H:%M").to_string(),
            id,
            merged_tip,
            subject: if title.is_empty() {
                "Untitled commit".into()
            } else {
                title.chars().take(200).collect()
            },
        })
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
            if let Some(report) = brief.json(
                path,
                name,
                "sykli",
                &["status", "--json"],
                "sykli-branch-status.v1",
            ) {
                brief.status(&mut repo, &report);
            }
            let history = local("git", path)
                .args([
                    "--no-replace-objects",
                    "--no-lazy-fetch",
                    "log",
                    "--no-patch",
                    "--no-notes",
                    "--no-show-signature",
                    "--first-parent",
                    "-3",
                    "--format=%ct%x00%H%x00%P%x00%s",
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
            } else if repo.changes[0].id != repo.commit && !repo.commit.is_empty() {
                brief.warnings.push(format!(
                    "{name}: checkout changed during refresh. Refresh again."
                ));
                repo.proof.clear();
                repo.branch.clear();
            }
            brief.repos.push(repo);
        }
        if let Some((_, path)) = paths.first() {
            if let Some(report) = brief.json(
                path,
                "Ohjaa",
                "ohjaa",
                &["review", "--list", "--json"],
                "ohjaa-pending.v1",
            ) {
                brief.pending(&report);
            }
        } else {
            brief
                .warnings
                .push("No readable checkout. Branches and decisions unavailable.".into());
        }
        let at = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
        brief.stamp = at.format("%d %b  %H:%M:%S UTC").to_string();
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
                repo.branch = branch.into();
                repo.commit = commit.into();
                repo.proof = proof.into();
            }
            let distance = row["ahead"].as_u64().zip(row["behind"].as_u64());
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
            if matches!(distance, Some((1.., 0))) {
                let required = row["land"]["needs"]["review"].as_bool();
                if required.is_none() {
                    self.warnings
                        .push(format!("{label}: review requirement unknown"));
                }
                match review {
                    "blocking" => reasons.push("blocking review".into()),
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
                                crate::event::short(commit)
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
    fn current_work_and_other_branches_stay_separate() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            ..Default::default()
        };
        let active = json!({"branch":"feature","current":true,"commit":"1234567890","proof":"proven",
            "review":"look","ahead":1,"behind":0,"land":{"approval":"needed","needs":{"review":true}}});
        let older = json!({"branch":"old","current":false,"commit":"aaa","proof":"failed",
            "review":"none","ahead":2,"behind":3,"land":{"approval":"behind"}});
        b.status(&mut repo, &json!({"warnings":[],"branches":[older,active]}));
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
        b.status(&mut Repo::default(),&json!({"warnings":["missing base"],"branches":[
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
