//! A point-in-time local reading. Never turn old occurrence flags into pending decisions.
use crate::local::{BoundedOutput, local};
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
    /// WP-13 (leon#11): the open-PR status of the current branch, composed
    /// from one bounded `gh` read and one bounded `sykli status --pr` read
    /// (`src/pr_status.rs`, contract `sykli-status-pr.v1`). `None` is the
    /// silent absence — no GitHub remote, a detached HEAD, or no open PR;
    /// a failed read says unknown on the repo's own PR line, never a
    /// verdict. Projection-only: it never touches the branch-status proof,
    /// which stays the proof source.
    pub pr: Option<crate::pr_status::PrContext>,
}

// Revision 2 owner choice for this local package: retain `partial proof`.
// Reason-source spelling remains an open owner decision under §9.
/// Map a branch-proof token to its display reason.
///
/// The outer `None` means proof is unavailable (`unknown` or an unrecognized
/// token). `Some(None)` is `proven`, which has no reason to display.
pub(crate) fn proof_reason(proof: &str) -> Option<Option<&'static str>> {
    match proof {
        "proven" => Some(None),
        "failed" => Some(Some("checks failed")),
        "conflict" => Some(Some("check results conflict")),
        "none" => Some(Some("no proof for this commit")),
        "pending" => Some(Some("checks pending")),
        "partial" => Some(Some("partial proof")),
        "stale" => Some(Some("proof stale")),
        _ => None,
    }
}

/// Apply a commit-status cross-check result to a repo's display state
/// (CL-02-L L-1…L-3). The branch-status document stays the proof source
/// (L-1); the commit-status result can only make the display more
/// conservative:
///
/// - `proof_unavailable` (L-2 unsupported schema, L-3 v2 `unknown` verdict
///   or any `affects_current: true` gap) forces `repo.proof = "unknown"` —
///   not a recognized `proof_reason` token, so the checks station renders
///   Unknown, never green — and `status_known = false`, despite a readable
///   branch verdict.
/// - Gap lines (L-5, capped at the commit-status boundary) are ALWAYS
///   surfaced as warnings — current-affecting and non-current alike.
/// - Any warning or gap line marks `status_known = false`: missing
///   coverage is said, never rendered as a clean result.
/// - A clean result (recognized verdict, no gaps, no warnings) changes
///   nothing.
///
/// Projection-only (L-4): this writes no occurrence file and no SQLite row.
fn apply_commit_status(
    brief: &mut Brief,
    repo: &mut Repo,
    name: &str,
    cs: crate::commit_status::CommitStatus,
) {
    let had_warnings = !cs.warnings.is_empty();
    let had_gap_lines = !cs.gap_lines.is_empty();
    brief.warnings.extend(cs.warnings);
    for line in &cs.gap_lines {
        brief.warnings.push(format!("{name}: {line}"));
    }
    if cs.proof_unavailable {
        repo.proof = "unknown".into();
        repo.status_known = false;
        // L-3 / review blocking: proof unavailable must always be visible.
        // Defense in depth — every current producer path already attaches
        // a warning or gap line, but a future path must not silently
        // render unavailable proof as complete coverage.
        if !had_warnings && !had_gap_lines {
            brief
                .warnings
                .push(format!("{name}: commit proof unavailable"));
        }
    }
    if had_warnings || had_gap_lines {
        repo.status_known = false;
    }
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
                .output_bounded();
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
            // CL-02-L L-1: cross-check the checked-out HEAD's commit status
            // (`sykli status --commit HEAD --json`, dual-read v1 + shadow
            // v2). The branch document stays the proof source; the
            // commit-status document can only force "proof unavailable" +
            // Unknown station (L-3) or add visible warnings (L-2, L-5) —
            // never replace a readable branch proof. Projection-only
            // (L-4): this read writes nothing; history stays readable.
            if let Some(head) = repo.changes.first() {
                let cs = crate::commit_status::read(path, name, &head.id);
                apply_commit_status(&mut brief, &mut repo, name, cs);
            }
            // WP-13 (leon#11): the open-PR status of the current branch.
            // One bounded `gh pr list` read detects the PR, one bounded
            // `sykli status --pr N --json` read composes its review, gate
            // and CI (contract sykli-status-pr.v1). Silent absence where
            // there is nothing to ask; a failed read says unknown on the
            // repo's own PR line. Projection-only: the branch-status proof
            // stays the proof source.
            repo.pr = crate::pr_status::read(path);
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
        let out = match local(tool, path).args(args).output_bounded() {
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
            match proof_reason(proof) {
                Some(Some(reason)) => reasons.push(reason.into()),
                Some(None) => (),
                None => self.warnings.push(format!("{label}: proof unavailable")),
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

    // Ratified draft-sykli-proof-v2.md §7 Leon vector: proof "pending"
    // stays visible as "checks pending" in proof_reason.
    #[test]
    fn proof_pending_surfaces_as_checks_pending() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            ..checkout("aaa")
        };
        b.status(
            &mut repo,
            &json!({"warnings":[],"branches":[
                {"current":true,"branch":"topic","commit":"aaa","proof":"pending","review":"none",
                 "ahead":1,"behind":0,"land":{"approval":"not-needed","needs":{"review":false}}}
            ]}),
        );
        assert_eq!(repo.proof, "pending");
        assert_eq!(repo.branch, "topic");
        assert_eq!(repo.ahead, Some(1));
        assert_eq!(repo.review, "not-needed");
        assert_eq!(repo.approval, "not-needed");
        assert!(repo.status_known);
        assert_eq!(b.blocked, ["demo / topic: checks pending"]);
        assert!(b.other.is_empty() && b.decisions.is_empty() && b.warnings.is_empty());
    }

    #[test]
    fn unrecognized_proof_token_is_a_visible_warning() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            ..checkout("aaa")
        };
        // Branch `passed` is not a documented branch-proof token. Unknown
        // tokens must warn instead of passing silently or inventing a reason.
        b.status(
            &mut repo,
            &json!({"warnings":[],"branches":[
                {"current":true,"branch":"topic","commit":"aaa","proof":"passed","review":"none",
                 "ahead":1,"behind":0,"land":{"approval":"not-needed","needs":{"review":false}}}
            ]}),
        );
        assert_eq!(b.warnings, ["demo / topic: proof unavailable"]);
        assert!(b.blocked.is_empty() && b.other.is_empty() && b.decisions.is_empty());
        assert!(!repo.status_known);
        assert_eq!(repo.proof, "passed");
    }

    #[test]
    fn proof_token_table_maps_recognized_reasons_and_unknown_warnings() {
        let read = |token: &str| {
            let mut b = Brief::default();
            let mut repo = Repo {
                name: "demo".into(),
                ..checkout("aaa")
            };
            b.status(
                &mut repo,
                &json!({"warnings":[],"branches":[
                    {"current":true,"branch":"topic","commit":"aaa","proof":token,"review":"none",
                     "ahead":1,"behind":0,"land":{"approval":"not-needed","needs":{"review":false}}}
                ]}),
            );
            (b, repo)
        };
        for (token, reason) in [
            ("proven", None),
            ("failed", Some("checks failed")),
            ("conflict", Some("check results conflict")),
            ("none", Some("no proof for this commit")),
            ("pending", Some("checks pending")),
            ("partial", Some("partial proof")),
            ("stale", Some("proof stale")),
        ] {
            let (b, repo) = read(token);
            let expected = reason
                .map(|reason| format!("demo / topic: {reason}"))
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(b.blocked, expected, "{token}");
            assert!(b.other.is_empty() && b.decisions.is_empty(), "{token}");
            assert!(b.warnings.is_empty(), "{token}: {:?}", b.warnings);
            assert!(repo.status_known, "{token}");
            assert_eq!(repo.proof, token);
        }
        for token in ["unknown", "passed", "future-token"] {
            let (b, repo) = read(token);
            assert_eq!(b.warnings, ["demo / topic: proof unavailable"], "{token}");
            assert!(b.blocked.is_empty() && b.other.is_empty() && b.decisions.is_empty());
            assert!(!repo.status_known, "{token}");
            assert_eq!(repo.proof, token);
        }
    }

    #[test]
    fn base_absent_or_present_is_ignored_without_losing_readable_rows() {
        let document = |base: Option<serde_json::Value>| {
            let mut doc = json!({"warnings":[],"branches":[
                {"current":true,"branch":"topic","commit":"aaa","proof":"partial","review":"none",
                 "ahead":1,"behind":0,"land":{"approval":"not-needed","needs":{"review":false}}}
            ]});
            if let Some(base) = base {
                doc["base"] = base;
            }
            doc
        };
        for base in [None, Some(json!("main"))] {
            let mut b = Brief::default();
            let mut repo = Repo {
                name: "demo".into(),
                ..checkout("aaa")
            };
            b.status(&mut repo, &document(base));
            assert!(b.warnings.is_empty());
            assert_eq!(b.blocked, ["demo / topic: partial proof"]);
            assert!(b.other.is_empty() && b.decisions.is_empty());
            assert!(repo.status_known);
            assert_eq!(repo.proof, "partial");
        }
    }

    // D-05 direction is ratified for local shadow implementation; the concrete
    // default/display change still requires independent review and D-15 owner
    // approval before landing. Partial/stale are advisory reasons, not proof.
    #[test]
    fn partial_and_stale_proof_tokens_are_recognized_advisory_reasons() {
        for (token, reason) in [("partial", "partial proof"), ("stale", "proof stale")] {
            let mut b = Brief::default();
            let mut repo = Repo {
                name: "demo".into(),
                ..checkout("aaa")
            };
            b.status(
                &mut repo,
                &json!({"warnings":[],"branches":[
                    {"current":true,"branch":"topic","commit":"aaa","proof":token,"review":"none",
                     "ahead":1,"behind":0,"land":{"approval":"not-needed","needs":{"review":false}}}
                ]}),
            );
            assert!(b.warnings.is_empty(), "{token}");
            assert_eq!(b.blocked, [format!("demo / topic: {reason}")], "{token}");
            assert!(b.other.is_empty() && b.decisions.is_empty(), "{token}");
            assert!(repo.status_known, "{token}");
            assert_eq!(repo.proof, token);
        }
    }

    // WP-00/D-05 cross-domain asymmetry (Toimija open decision): this fixture
    // carries an explicit "base":null, but Leon's Value-based consumer never
    // reads doc["base"] (distance comes only from ahead/behind, so the null
    // pair above produces the visible "distance to base unknown" gap). On the
    // same shape, Toimija's typed SykliStatus decode fails wholesale (per
    // adversarial review); aligning that decode with Leon's lenient
    // field-ignoring read remains an open Toimija owner decision. Readable
    // items and warnings must survive either way.
    #[test]
    fn base_field_is_ignored_while_readable_items_survive_the_gap() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            ..checkout("bbb")
        };
        b.status(&mut repo, &json!({"base":null,"warnings":["base fetch failed"],"branches":[
            {"current":true,"branch":"topic","commit":"bbb","proof":"pending","review":"none",
             "ahead":null,"behind":null},
            {"current":false,"branch":"older","commit":"ccc","proof":"failed","review":"blocking",
             "ahead":2,"behind":3},
            {"branch":"broken"}
        ]}));
        assert_eq!(
            b.warnings,
            [
                "demo: base fetch failed",
                "demo / topic: distance to base unknown",
                "demo: unreadable branch",
            ]
        );
        assert_eq!(b.blocked, ["demo / topic: checks pending"]);
        assert_eq!(
            b.other,
            ["demo / older: 3 commits behind the fetched base · checks failed · blocking review"]
        );
        assert_eq!(repo.proof, "pending");
        assert_eq!(repo.ahead, None);
        assert!(repo.review.is_empty() && repo.approval.is_empty());
        assert!(!repo.status_known);
    }

    // CL-02-L L-3: a commit-status cross-check that forces proof
    // unavailable overrides a readable branch proof — Unknown station,
    // never green — and surfaces the gap lines as warnings (L-5).
    #[test]
    fn commit_status_unavailable_forces_unknown_despite_readable_branch_proof() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            proof: "proven".into(),
            status_known: true,
            ..checkout("aaa")
        };
        let cs = crate::commit_status::CommitStatus {
            proof_unavailable: true,
            gap_lines: vec!["unreadable_journal (clone-unknown) · run abc".into()],
            warnings: vec![],
        };
        apply_commit_status(&mut b, &mut repo, "demo", cs);
        assert_eq!(repo.proof, "unknown");
        assert!(!repo.status_known);
        assert_eq!(
            b.warnings,
            ["demo: unreadable_journal (clone-unknown) · run abc"]
        );
        // "unknown" is not a recognized proof_reason token: the checks
        // station renders Unknown, and proof_reason returns None.
        assert_eq!(proof_reason(&repo.proof), None);
    }

    // CL-02-L L-3: non-current gaps stay visible (as gap lines, always
    // surfaced as warnings) and mark the status not fully known, but do
    // NOT override a readable branch proof.
    #[test]
    fn commit_status_non_current_gaps_do_not_override_branch_proof() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            proof: "proven".into(),
            status_known: true,
            ..checkout("aaa")
        };
        let cs = crate::commit_status::CommitStatus {
            proof_unavailable: false,
            gap_lines: vec!["unreadable_receipt (tree) · record r.json".into()],
            warnings: vec![],
        };
        apply_commit_status(&mut b, &mut repo, "demo", cs);
        assert_eq!(repo.proof, "proven");
        assert!(!repo.status_known);
        assert_eq!(
            b.warnings,
            ["demo: unreadable_receipt (tree) · record r.json"]
        );
    }

    // CL-02-L L-3 / review blocking: proof unavailable must always be
    // visible — even if a future producer path sets the flag without
    // attaching a warning or gap line, the display says so explicitly.
    #[test]
    fn commit_status_unavailable_without_explanation_still_warns() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            proof: "proven".into(),
            status_known: true,
            ..checkout("aaa")
        };
        let cs = crate::commit_status::CommitStatus {
            proof_unavailable: true,
            gap_lines: vec![],
            warnings: vec![],
        };
        apply_commit_status(&mut b, &mut repo, "demo", cs);
        assert_eq!(repo.proof, "unknown");
        assert!(!repo.status_known);
        assert_eq!(b.warnings, ["demo: commit proof unavailable"]);
    }

    // CL-02-L L-1: a clean commit-status cross-check changes nothing —
    // the branch-status proof stands.
    #[test]
    fn commit_status_clean_result_leaves_branch_proof_untouched() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            proof: "proven".into(),
            status_known: true,
            ..checkout("aaa")
        };
        let cs = crate::commit_status::CommitStatus::default();
        apply_commit_status(&mut b, &mut repo, "demo", cs);
        assert_eq!(repo.proof, "proven");
        assert!(repo.status_known);
        assert!(b.warnings.is_empty());
    }

    // CL-02-L L-2: a commit-status read failure (cannot run sykli) forces
    // proof unavailable even when the branch proof was readable.
    #[test]
    fn commit_status_read_failure_forces_unknown() {
        let mut b = Brief::default();
        let mut repo = Repo {
            name: "demo".into(),
            proof: "proven".into(),
            status_known: true,
            ..checkout("aaa")
        };
        let cs = crate::commit_status::CommitStatus {
            proof_unavailable: true,
            gap_lines: vec![],
            warnings: vec!["demo: cannot run sykli status --commit: …".into()],
        };
        apply_commit_status(&mut b, &mut repo, "demo", cs);
        assert_eq!(repo.proof, "unknown");
        assert!(!repo.status_known);
        assert_eq!(b.warnings, ["demo: cannot run sykli status --commit: …"]);
    }
}
