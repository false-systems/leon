//! Selected run only. Never copy logs, arguments or output into UI state.
use super::*;
use crate::event::short;
use crate::local::BoundedOutput;
use route::Step;

type Outcomes = Vec<(String, String)>;

fn outcomes(e: &Event, report: &Value) -> Option<Outcomes> {
    if report["schema"] != "sykli-run-status.v1"
        || report["state"] != "completed"
        || report["run"] != e.run
        || report["outcome"] != e.status
        || report["subject"]["tree"] != e.tree
        || (!e.commit.is_empty() && report["subject"]["commit"] != e.commit)
    {
        return None;
    }
    let tasks = report["tasks"].as_array()?;
    if tasks.is_empty() {
        return None;
    }
    let mut names = BTreeSet::new();
    let mut rows = Vec::new();
    for task in tasks {
        let name = task["name"].as_str()?;
        let state = task["state"].as_str()?;
        if name.trim().is_empty()
            || name.chars().any(char::is_control)
            || !names.insert(name)
            || !matches!(
                state,
                "pending"
                    | "running"
                    | "passed"
                    | "failed"
                    | "errored"
                    | "cached"
                    | "blocked"
                    | "interrupted"
                    | "lost"
            )
        {
            return None;
        }
        rows.push((name.to_owned(), state.to_owned()));
    }
    rows.sort_by_key(|(_, state)| match state.as_str() {
        "failed" | "errored" => 0,
        "passed" | "cached" => 2,
        _ => 1,
    });
    Some(rows)
}

fn read(path: &Path, e: &Event) -> Option<Outcomes> {
    if e.run.len() != 64 || !crate::raw::digest(&e.run) {
        return None;
    }
    let out = crate::local::local("sykli", path)
        .args(["status", "--run", &e.run, "--json"])
        .output_bounded()
        .ok()?;
    out.status.success().then_some(())?;
    outcomes(e, &serde_json::from_slice(&out.stdout).ok()?)
}

#[derive(Default)]
pub(in crate::ui) struct Checks {
    event: Option<Event>,
    loading: bool,
    retry_at: Option<Instant>,
    rows: Option<Outcomes>,
}

impl Checks {
    pub(super) fn for_event(&self, event: &Event) -> Option<&Outcomes> {
        self.rows
            .as_ref()
            .filter(|_| self.event.as_ref() == Some(event))
    }

    fn reuse(&self, event: &Event, now: Instant) -> bool {
        self.event.as_ref() == Some(event)
            && (self.loading || self.rows.is_some() || self.retry_at.is_some_and(|at| now < at))
    }

    fn request(&mut self, e: &Event, paths: &[(String, PathBuf)], cx: &mut Context<Leon>) {
        if self.reuse(e, Instant::now()) {
            return;
        }
        *self = Self {
            event: Some(e.clone()),
            retry_at: Some(Instant::now() + Duration::from_secs(30)),
            ..Self::default()
        };
        let Some((_, path)) = paths.iter().find(|(repo, _)| repo == &e.repo) else {
            return;
        };
        let path = path.clone();
        let event = e.clone();
        self.loading = true;
        cx.spawn(async move |weak, cx| {
            let (event, rows) = cx
                .background_executor()
                .spawn(async move {
                    let rows = read(&path, &event);
                    (event, rows)
                })
                .await;
            let _ = weak.update(cx, |v, cx| {
                if v.checks.event.as_ref() == Some(&event) {
                    v.checks.rows = rows;
                    v.checks.retry_at = Some(Instant::now() + Duration::from_secs(30));
                    v.checks.loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn panel(
        &mut self,
        w: &Worker,
        picked: Option<Step<'_>>,
        data: &Snapshot,
        paths: &[(String, PathBuf)],
        cx: &mut Context<Leon>,
    ) -> Option<Div> {
        let mut panel = col()
            .mt_3()
            .flex_none()
            .pt_2()
            .gap_1()
            .border_t_1()
            .border_color(rgb(INK));
        let event = match picked? {
            Step::Record(e) if e.kind == "check.finished" && data.repos.contains(&e.repo) => e,
            Step::Context(_) | Step::Tool(..) => {
                let tip = w.nearby.as_ref().filter(|t| t.at >= w.task_since)?;
                panel = panel.child(label(
                    format!(
                        "CHECKOUT ONLY   /   {}   /   {}   /   NOT ATTRIBUTED TO AGENT",
                        tip.repo,
                        short(&tip.commit)
                    ),
                    MUTED,
                ));
                if !matches!(picked, Some(Step::Context(_))) {
                    panel = panel.child(title(tip.subject.clone()));
                }
                let Some(e) = checkout_check(tip, data) else {
                    return Some(panel.child(title(if !data.repos.contains(&tip.repo) {
                        "Live only · no checkout-wide check history."
                    } else if data.incomplete.contains(&tip.repo) {
                        "Check history is incomplete."
                    } else {
                        "No unique check result for these files."
                    })));
                };
                panel = panel.child(title(format!(
                    "{} on this file snapshot · {}",
                    e.headline(),
                    detail::stamp(e.at.timestamp())
                )));
                e
            }
            _ => return None,
        };
        if event.run.is_empty() {
            return Some(panel.child(label("No run ID recorded for this check.", MUTED)));
        }
        self.request(event, paths, cx);
        panel = panel.child(label(
            format!("SYKLI TASKS   /   RUN {}", short(&event.run)),
            MUTED,
        ));
        if let Some(rows) = &self.rows {
            for (name, state) in rows {
                let ink = match state.as_str() {
                    "passed" => 0x007564,
                    "cached" => MUTED,
                    _ => RUST,
                };
                panel = panel.child(
                    row()
                        .gap_3()
                        .child(div().w(px(6.)).h(px(19.)).bg(rgb(ink)))
                        .child(
                            div()
                                .w(px(105.))
                                .child(label(state.to_uppercase(), ink).text_size(px(13.))),
                        )
                        .child(title(name.clone()).min_w_0().flex_1()),
                );
            }
        } else {
            panel = panel.child(label(
                if self.loading {
                    "Reading task results…"
                } else {
                    "Task breakdown unavailable for this run."
                },
                MUTED,
            ));
        }
        Some(panel)
    }
}

fn checkout_check<'a>(tip: &Tip, data: &'a Snapshot) -> Option<&'a Event> {
    // Only the pinned stores have checkout-wide coverage. The live overlay
    // deliberately excludes other sessions, including possible newer failures.
    if !data.repos.contains(&tip.repo) || data.incomplete.contains(&tip.repo) {
        return None;
    }
    let mut matches = data.events.iter().filter(|e| {
        e.kind == "check.finished"
            && e.repo == tip.repo
            && !tip.tree.is_empty()
            && e.tree == tip.tree
    });
    let first = matches.next()?;
    (!matches.any(|e| e.at == first.at && (e.run != first.run || e.status != first.status)))
        .then_some(first)
}

#[cfg(test)]
mod tests {
    use super::{Checks, Event, Snapshot, Tip, Value, checkout_check, outcomes};
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn check() -> Event {
        Event {
            kind: "check.finished".into(),
            repo: "demo".into(),
            tree: "snapshot".into(),
            status: "failed".into(),
            run: "first".into(),
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "requires installed Sykli and a retained local run, see README"]
    fn local_task_breakdown_matches_the_selected_run() {
        let run = std::env::var("LEON_TEST_RUN").expect("set LEON_TEST_RUN to a local run ID");
        let path = std::env::current_dir().unwrap();
        let dir = crate::local::git_dir(&path).unwrap();
        let mut events = vec![];
        let mut gaps = vec![];
        crate::raw::scan(&mut events, &mut gaps, "leon", &dir, false);
        assert!(gaps.is_empty(), "{gaps:?}");
        let mut event = events
            .into_iter()
            .find(|e| e.kind == "check.finished" && e.run == run)
            .expect("missing check event");
        let rows = super::read(&path, &event)
            .expect("the installed Sykli must return matching task results");
        assert!(!rows.is_empty());
        event.run = "0".repeat(64);
        assert!(super::read(&path, &event).is_none());
    }

    #[test]
    fn unavailable_runs_are_retried_but_pending_and_loaded_runs_are_not() {
        let event = check();
        let now = Instant::now();
        let mut state = Checks {
            event: Some(event.clone()),
            loading: true,
            retry_at: Some(now + Duration::from_secs(30)),
            ..Default::default()
        };
        assert!(state.reuse(&event, now));
        state.loading = false;
        assert!(state.reuse(&event, now));
        assert!(!state.reuse(&event, now + Duration::from_secs(31)));
        state.rows = Some(vec![("test".into(), "passed".into())]);
        assert!(state.reuse(&event, now + Duration::from_secs(60)));
    }

    #[test]
    fn only_task_names_and_states_from_the_selected_run() {
        let report = json!({
            "schema":"sykli-run-status.v1","state":"completed","run":"first",
            "outcome":"failed","subject":{"tree":"snapshot","commit":null},
            "receipt":{"stdout":"not for the UI"},
            "tasks":[{"name":"build","state":"cached"},{"name":"package","state":"blocked"},{"name":"tests","state":"failed","attempts":[{"stderr":"private"}]}]
        });
        let event = check();
        assert_eq!(
            outcomes(&event, &report).unwrap(),
            [
                ("tests".into(), "failed".into()),
                ("package".into(), "blocked".into()),
                ("build".into(), "cached".into())
            ]
        );
        for key in ["schema", "run", "state", "outcome", "subject", "tasks"] {
            let mut other = report.clone();
            other[key] = Value::Null;
            assert!(outcomes(&event, &other).is_none());
        }
        let mut partial = report;
        partial["tasks"][1]["state"] = json!("unrecognized");
        assert!(outcomes(&event, &partial).is_none());
    }

    #[test]
    fn scope_is_not_enough_without_matching_files_and_an_unambiguous_run() {
        let tip = Tip {
            at: 100,
            repo: "demo".into(),
            commit: "head".into(),
            tree: "snapshot".into(),
            subject: "title".into(),
        };
        let mut data = Snapshot {
            repos: vec!["demo".into()],
            events: vec![
                Event {
                    repo: "other".into(),
                    ..check()
                },
                Event {
                    tree: "earlier".into(),
                    ..check()
                },
            ],
            ..Default::default()
        };
        assert!(checkout_check(&tip, &data).is_none());
        data.events.push(check());
        assert_eq!(checkout_check(&tip, &data), Some(&check()));
        // A live-only repo has just this agent's checks. A later result
        // from another session on the same files may have been filtered out.
        let mut live = data.clone();
        live.repos.clear();
        assert!(checkout_check(&tip, &live).is_none());
        let mut partial = data.clone();
        partial.incomplete.insert(tip.repo.clone());
        assert!(checkout_check(&tip, &partial).is_none());
        data.events.push(Event {
            run: "second".into(),
            ..check()
        });
        assert!(checkout_check(&tip, &data).is_none());
    }

    #[test]
    fn newer_or_unreadable_run_reports_are_never_the_selected_runs_proof() {
        let event = check();
        let report = json!({
            "schema":"sykli-run-status.v1","state":"completed","run":"first",
            "outcome":"failed","subject":{"tree":"snapshot","commit":null},
            "tasks":[{"name":"tests","state":"failed"}]
        });
        assert_eq!(
            outcomes(&event, &report).unwrap(),
            [("tests".into(), "failed".into())]
        );
        // A newer run's passing report is not the selected run's proof.
        let mut newer = report.clone();
        newer["run"] = json!("second");
        newer["outcome"] = json!("passed");
        newer["tasks"] = json!([{"name":"tests","state":"passed"}]);
        assert!(outcomes(&event, &newer).is_none());
        // Explicitly incomplete or contradictory evidence is never displayed.
        for (key, value) in [
            ("state", json!("running")),
            ("outcome", json!("passed")),
            ("schema", json!("sykli-run-status.v2")),
        ] {
            let mut other = report.clone();
            other[key] = value;
            assert!(outcomes(&event, &other).is_none(), "{key}");
        }
        let mut other_tree = report.clone();
        other_tree["subject"]["tree"] = json!("elsewhere");
        assert!(outcomes(&event, &other_tree).is_none());
        let mut unreadable = report.clone();
        unreadable["tasks"] = json!("not a list");
        assert!(outcomes(&event, &unreadable).is_none());
        let mut empty = report.clone();
        empty["tasks"] = json!([]);
        assert!(outcomes(&event, &empty).is_none());
        // A different commit is different evidence, even for the same run.
        let committed = Event {
            commit: "abc".into(),
            ..check()
        };
        let mut other_commit = report.clone();
        other_commit["subject"]["commit"] = json!("def");
        assert!(outcomes(&committed, &other_commit).is_none());
        other_commit["subject"]["commit"] = json!("abc");
        assert!(outcomes(&committed, &other_commit).is_some());
    }
}
