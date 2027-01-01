use super::*;
use crate::brief::{Brief, Repo};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Station {
    Pass(&'static str),
    Hold(&'static str),
    Skip(&'static str),
    Unknown(&'static str),
}

fn stations(r: &Repo, linux: bool) -> [Station; 3] {
    use Station::*;
    let checks = match r.proof.as_str() {
        "proven" => Pass("Passed"),
        "failed" => Hold("Failed"),
        "conflict" => Hold("Conflict"),
        "pending" => Hold("Pending"),
        "partial" => Hold("Partial"),
        "stale" => Hold("Stale"),
        "none" => Hold("No proof"),
        _ => Unknown("Unknown"),
    };
    if linux {
        return [checks, Unknown("Not saved"), Unknown("Not saved")];
    }
    let review = match r.review.as_str() {
        "fine" => Pass("Passed"),
        "overruled" => Skip("Overruled"),
        "look" => Skip("Look"),
        "blocking" => Hold("Blocking"),
        "needed" => Hold("Needed"),
        "not-needed" => Skip("Not required"),
        "at-base" => Skip("At base"),
        _ => Unknown("Unknown"),
    };
    let approval = match r.approval.as_str() {
        "approved" => Pass("Approved"),
        "not-needed" => Skip("Not required"),
        "at-base" => Skip("At base"),
        "needed" => Hold("Needs you"),
        "stale" => Hold("Stale"),
        _ => Unknown("Unknown"),
    };
    [checks, review, approval]
}

mod express;
mod rail;
mod records;

fn track(data: &Brief, repo: &Repo, linux: bool) -> ([Station; 3], bool) {
    let mut gates = stations(repo, linux);
    let mut blocked = gates.iter().any(|g| matches!(g, Station::Hold(_)));
    let key = format!("{} / {}: ", repo.name, repo.branch);
    for reasons in data.blocked.iter().filter_map(|s| s.strip_prefix(&key)) {
        blocked = true;
        // The Linux snapshot records holds, not successful gate outcomes.
        if linux {
            for reason in reasons.split(" · ") {
                match reason {
                    "blocking review" => gates[1] = Station::Hold("Blocking"),
                    "needs a current review" => gates[1] = Station::Hold("Needed"),
                    "waiting for approval" => gates[2] = Station::Hold("Needs you"),
                    _ => (),
                }
            }
        }
    }
    (gates, blocked)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Focus {
    #[default]
    Overview,
    Checkout(usize),
}

#[derive(Default)]
pub(super) struct State {
    pub(super) open_row: Option<usize>,
    checkouts: bool,
    data: Option<Brief>,
    /// WP-13 (leon#11): the open-PR lines of each checkout, parallel to
    /// `data.repos` by index — the headline first, then the detail lines;
    /// empty per repo is the silent absence. Composed at the Express
    /// refresh, NOT in Brief::read (which the offline Linux reporter also
    /// runs and which must make no network read); empty for saved
    /// reports. A failed read says unknown in the lines, never a verdict.
    pr_lines: Vec<Vec<String>>,
    loading: bool,
    details: bool,
    focus: Focus,
    scroll: ScrollHandle,
    laptop: Option<crate::linux::Laptop>,
    pub(super) show_linux: bool,
    error: Option<String>,
}

impl State {
    fn finish_import(&mut self, result: Result<crate::linux::Laptop, String>) {
        match result {
            Ok(laptop) => {
                self.laptop = Some(laptop);
                self.show_linux = true;
                // A saved report carries no PR lines; the local ones must
                // not render against its repos.
                self.pr_lines.clear();
                self.reset();
            }
            Err(msg) => {
                self.scroll.set_offset(Point::default());
                self.error = Some(msg);
            }
        }
    }
    fn select(&mut self, focus: Focus) {
        self.focus = focus;
        self.details = false;
        self.scroll.set_offset(Point::default());
    }

    pub(super) fn express(&mut self) {
        self.checkouts = false;
        self.select(Focus::Overview);
    }

    fn reset(&mut self) {
        self.open_row = None;
        self.error = None;
        self.express();
    }

    pub(super) fn refresh(&mut self) {
        self.reset();
        self.show_linux = false;
        if !self.loading {
            self.data = None;
            self.pr_lines.clear();
        }
    }
}

impl<F> Leon<F> {
    fn open_event(&mut self, repo: &str, id: &str) {
        // The store may have refreshed since the user saw the row.
        if let Some(i) = self
            .data
            .events
            .iter()
            .position(|e| e.repo == repo && e.id == id)
        {
            self.switch(Tab::All);
            self.repo = Some(repo.to_owned());
            self.reset_filter();
            self.follow(i);
        }
    }
}

fn section(name: &str) -> Div {
    title(name.to_owned())
        .text_size(px(21.))
        .border_b_1()
        .border_color(rgb(INK))
        .pb_2()
        .flex_none()
}

// Each checkout reader can spawn several bounded children. Keep the process
// count bounded instead of creating one thread per repository.
const PR_READ_CONCURRENCY: usize = 4;

fn read_pr_lines(paths: &[(String, PathBuf)], data: &Brief) -> Vec<Vec<String>> {
    read_pr_lines_until(paths, data, Instant::now() + crate::child::CHILD_WAITS)
}

fn read_pr_lines_until(
    paths: &[(String, PathBuf)],
    data: &Brief,
    deadline: Instant,
) -> Vec<Vec<String>> {
    let jobs: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(i, (_, path))| {
            // The row displays what Brief::read captured: the confirmed
            // branch, or — where the report could not confirm one — the
            // displayed tip's OID. The reader rechecks that identity so a
            // checkout that moved says unknown rather than answering for
            // another row.
            let repo = data.repos.get(i);
            let branch = repo.map(|r| r.branch.as_str()).filter(|b| !b.is_empty());
            let head = if branch.is_none() {
                repo.and_then(|r| r.changes.first()).map(|c| c.id.as_str())
            } else {
                None
            };
            (path.as_path(), crate::pr_status::Displayed { branch, head })
        })
        .collect();
    read_pr_lines_with(&jobs, PR_READ_CONCURRENCY, move |path, displayed| {
        crate::pr_status::lines_until(path, displayed, deadline)
    })
}

/// Run independent checkout reads with bounded concurrency and restore their
/// declaration order. The production reader supplies one shared absolute
/// deadline and retains each child's own earlier limit.
fn read_pr_lines_with<'a>(
    jobs: &[(&Path, crate::pr_status::Displayed<'a>)],
    workers: usize,
    read: impl Fn(&Path, crate::pr_status::Displayed<'a>) -> Vec<String> + Sync,
) -> Vec<Vec<String>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    let next = AtomicUsize::new(0);
    let workers = workers.max(1).min(jobs.len()).min(PR_READ_CONCURRENCY);
    let mut done: Vec<(usize, Vec<String>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((path, displayed)) = jobs.get(i) else {
                            return done;
                        };
                        done.push((i, read(path, *displayed)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, lines)| lines).collect()
}

impl Leon {
    fn choose_linux(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Linux report".into()),
        });
        cx.spawn(async move |weak, cx| {
            let result = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    cx.background_executor()
                        .spawn(async move { crate::linux::read(&paths[0]) })
                        .await
                }
                Ok(Ok(None)) => return,
                _ => Err("Could not open the selected file.".into()),
            };
            let _ = weak.update(cx, |v, cx| {
                v.brief.finish_import(result);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn briefing(&mut self, cx: &mut Context<Self>) -> Div {
        let open = row()
            .id("open-linux")
            .cursor_pointer()
            .px_3()
            .h(px(32.))
            .hover(|s| s.bg(rgb(0xe4ddca)))
            .child(label("OPEN LINUX REPORT…", RUST))
            .on_click(cx.listener(Self::choose_linux));
        let imported = self.brief.laptop.as_ref().filter(|_| self.brief.show_linux);
        let Some(data) = imported.map(|l| &l.data).or(self.brief.data.as_ref()) else {
            if !self.brief.loading {
                self.brief.loading = true;
                let paths = self.library.checkouts.clone();
                cx.spawn(async move |weak, cx| {
                    let (data, pr_lines) = cx
                        .background_executor()
                        .spawn(async move {
                            let data = Brief::read(&paths);
                            // WP-13 (leon#11): compose PR status only in the
                            // desktop cockpit, never in Brief::read or the
                            // offline Linux reporter. Checkout readers overlap
                            // with a hard concurrency cap; a failed read says
                            // unknown, never a verdict.
                            let pr_lines = read_pr_lines(&paths, &data);
                            debug_assert_eq!(pr_lines.len(), data.repos.len());
                            (data, pr_lines)
                        })
                        .await;
                    let _ = weak.update(cx, |v, cx| {
                        v.brief.data = Some(data);
                        v.brief.pr_lines = pr_lines;
                        v.brief.loading = false;
                        cx.notify();
                    });
                })
                .detach();
            }
            return col()
                .p_8()
                .gap_3()
                .child(title("Reading local changes, checks and decisions…"))
                .child(row().child(open))
                .children(self.brief.error.clone().map(|msg| label(msg, RUST)))
                .child(label(
                    "The timeline is available while reports load.",
                    MUTED,
                ));
        };
        let linux = imported.is_some();
        let source = imported.map_or(LOCAL.to_owned(), |l| format!("LINUX  /  {}", l.host));
        let history_warnings: &[String] = if linux { &[] } else { &self.warnings };
        let missing = !linux
            && self
                .data
                .incomplete
                .iter()
                .any(|r| r != "Ohjaa home" && !data.repos.iter().any(|repo| repo.name == *r));
        let partial = !data.warnings.is_empty()
            || !history_warnings.is_empty()
            || missing
            || data.repos.is_empty();
        let focus = self.brief.focus;
        let selected = match focus {
            Focus::Checkout(i) => data.repos.get(i),
            Focus::Overview => None,
        };
        let mut header = row()
            .flex_none()
            .gap_3()
            .child(label(source, MUTED).flex_1().min_w_0().truncate())
            .child(label(data.stamp.clone(), MUTED).flex_none())
            .child(button(
                "checkouts",
                if self.brief.checkouts {
                    "BACK TO EXPRESS"
                } else {
                    "CHECKOUTS  →"
                },
                false,
                cx,
                |v| {
                    v.brief.checkouts = !v.brief.checkouts;
                    v.brief.select(Focus::Overview);
                },
            ))
            .when(
                partial || !data.other.is_empty() || !history_warnings.is_empty(),
                |h| {
                    let caption = match (partial, self.brief.details) {
                        (true, false) => "PARTIAL  /  SHOW NOTES",
                        (true, true) => "PARTIAL  /  HIDE NOTES",
                        (false, false) => "BRANCHES & NOTES",
                        (false, true) => "HIDE NOTES",
                    };
                    h.child(button(
                        "details",
                        caption,
                        partial || self.brief.details,
                        cx,
                        |s| {
                            s.brief.details = !s.brief.details;
                            s.brief.scroll.set_offset(Point::default());
                        },
                    ))
                },
            )
            .child(button(
                "update",
                if linux { LOCAL } else { "REFRESH" },
                false,
                cx,
                |s| s.brief.refresh(),
            ))
            .when(self.brief.laptop.is_some() && !linux, |h| {
                h.child(button("linux", "LINUX", false, cx, |s| {
                    s.brief.show_linux = true;
                    s.brief.reset();
                }))
            })
            .child(open);
        if linux {
            header = header.child(label("SAVED", RUST).flex_none());
        }
        let mut body = col()
            .id("brief-content")
            .track_scroll(&self.brief.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_8()
            .pb_6()
            .gap_2();
        if let Some(msg) = &self.brief.error {
            body = body.child(
                title(format!(
                    "Linux report not loaded: {msg} Displayed report unchanged."
                ))
                .text_color(rgb(RUST))
                .flex_none(),
            );
        }
        if self.brief.details {
            if !data.other.is_empty() {
                body = body.child(section("Other branches")).children(
                    data.other
                        .iter()
                        .map(|msg| div().flex_none().child(msg.clone())),
                );
            }
            if partial || !history_warnings.is_empty() {
                body = body.child(section("Source notes")).children(
                    data.warnings
                        .iter()
                        .chain(history_warnings)
                        .map(|msg| div().flex_none().child(msg.clone())),
                );
            }
        }
        if !self.brief.checkouts {
            return col()
                .flex_1()
                .min_h_0()
                .child(header.mx_8())
                .child(body.child(express::page(data, partial, linux, self, cx)));
        }
        if let Some(repo) = selected {
            body = body.child(
                row()
                    .gap_4()
                    .flex_none()
                    .child(title(repo.name.clone()).text_size(px(36.)).truncate())
                    .child(label(repo.branch.clone(), MUTED).truncate())
                    .child(button("all-checkouts", "ALL CHECKOUTS", false, cx, |v| {
                        v.brief.select(Focus::Overview)
                    })),
            );
        }
        if linux {
            body = body.child(
                label(
                    format!("SAVED REPORT    /    TIMELINE AND KNOWLEDGE STAY ON {LOCAL}"),
                    RUST,
                )
                .flex_none(),
            );
        }
        if !data.blocked.is_empty() {
            for msg in &data.blocked {
                body = body.child(title(msg.clone()).text_color(rgb(RUST)).flex_none());
            }
        } else if missing || data.repos.is_empty() || data.repos.iter().any(|r| !r.status_known) {
            let proven = data.repos.iter().filter(|r| r.proof == "proven").count();
            let text = if proven == 0 {
                "Checked-out branch status incomplete.".to_string()
            } else {
                format!(
                    "Passing checks on {proven} checked-out branches. Branch reports are partial."
                )
            };
            body = body.child(label(text, RUST).flex_none());
        }
        if let Focus::Checkout(i) = focus
            && let Some(repo) = selected
        {
            body = body.child(label("RECENT COMMITS    /    UTC", MUTED).flex_none());
            for (j, change) in repo.changes.iter().enumerate() {
                let name = repo.name.clone();
                let id = change.id.clone();
                let matched = (!linux)
                    .then(|| records::Records::read(&self.data, &name, change).primary())
                    .flatten();
                let line = row()
                    .gap_3()
                    .py_1()
                    .flex_none()
                    .child(label(change.stamp.clone(), MUTED).flex_none())
                    .child(label(id.chars().take(8).collect::<String>(), MUTED).flex_none())
                    .child(
                        div()
                            .text_size(px(15.))
                            .flex_1()
                            .min_w_0()
                            .child(change.subject.clone()),
                    );
                if let Some(event) = matched {
                    let event_id = event.id.clone();
                    body = body.child(
                        line.id(("change", 3 * i + j))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xe4ddca)))
                            .child(label("EVENTS  →", RUST))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_event(&name, &event_id);
                                cx.notify();
                            })),
                    );
                } else {
                    body = body.child(line);
                }
            }
        }
        if !data.repos.is_empty() {
            let at_base = !linux
                && data.repos.iter().all(|r| {
                    r.review == "at-base" && r.approval == "at-base" && !r.changes.is_empty()
                });
            let mut tracks = col().flex_none().child(rail::headings(at_base));
            for (i, repo) in data.repos.iter().enumerate() {
                let chosen = focus == Focus::Checkout(i);
                let caption = repo
                    .changes
                    .first()
                    .map_or_else(|| "History unavailable".to_string(), |c| c.subject.clone());
                let (gates, blocked) = track(data, repo, linux);
                let inspect = if chosen {
                    "Selected"
                } else if matches!(gates[2], Station::Hold(_)) {
                    "Needs you  →"
                } else if blocked {
                    "Blocked  →"
                } else {
                    "Changes  →"
                };
                // WP-13 (leon#11): the open-PR status of the current
                // branch, one said line — silent where there is no PR to
                // ask about, unknown where a read failed. Saved reports
                // carry none, and local lines never render against them.
                let pr_line = (!linux)
                    .then(|| {
                        self.brief
                            .pr_lines
                            .get(i)
                            .and_then(|lines| lines.first())
                            .cloned()
                    })
                    .flatten();
                let lane = rail::lane(
                    i,
                    data.repos.len(),
                    gates,
                    blocked,
                    repo.changes.first().filter(|_| at_base),
                )
                .child(
                    row()
                        .absolute()
                        .left(relative(0.135))
                        .top(px(4.))
                        .w(relative(0.34))
                        .gap_3()
                        .child(
                            title(repo.name.clone())
                                .max_w(relative(0.45))
                                .text_size(px(22.))
                                .truncate(),
                        )
                        .child(
                            div()
                                .text_size(px(15.))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(caption),
                        ),
                )
                .child(
                    col()
                        .absolute()
                        .left(relative(0.882))
                        .w(relative(0.118))
                        .top(px(20.))
                        .child(title(inspect).text_size(px(16.)))
                        .child(
                            label(
                                if repo.branch.is_empty() {
                                    "Unknown".into()
                                } else {
                                    repo.branch.clone()
                                },
                                MUTED,
                            )
                            .truncate(),
                        )
                        .when_some(pr_line, |s, line| s.child(label(line, MUTED).truncate())),
                )
                .id(("lane", i))
                .cursor_pointer()
                .when(chosen, |s| s.text_color(rgb(RUST)))
                .hover(|s| s.text_color(rgb(RUST)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.brief.select(if chosen {
                        Focus::Overview
                    } else {
                        Focus::Checkout(i)
                    });
                    cx.notify();
                }));
                tracks = tracks.child(lane.flex_none());
            }
            body = body.child(tracks);
        }
        col().flex_1().min_h_0().child(header.mx_8()).child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::Tab;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn returning_to_express_keeps_the_linux_snapshot() {
        let mut v = super::super::tests::view();
        v.switch(Tab::Briefing);
        v.brief.finish_import(Ok(crate::linux::Laptop {
            host: "linux".into(),
            data: Default::default(),
            work: vec![],
        }));
        v.brief.checkouts = true;
        v.switch(Tab::Briefing);
        assert!(v.brief.show_linux && !v.brief.checkouts);
    }

    #[test]
    fn failed_import_reveals_error_above_previous_report() {
        let mut state = super::State::default();
        state.finish_import(Ok(crate::linux::Laptop {
            host: "old".into(),
            data: Default::default(),
            work: vec![],
        }));
        state
            .scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(-700.)));
        state.finish_import(Err("invalid file".into()));
        assert_eq!(state.scroll.offset(), gpui::Point::default());
        assert_eq!(state.error.as_deref(), Some("invalid file"));
        assert_eq!(state.laptop.as_ref().unwrap().host, "old");
        state.refresh();
        assert!(state.error.is_none());
    }

    #[test]
    fn an_expired_shared_refresh_marks_every_checkout_unknown() {
        let paths: Vec<_> = (0..8)
            .map(|i| {
                (
                    format!("repo-{i}"),
                    std::path::PathBuf::from(format!("/missing/{i}")),
                )
            })
            .collect();
        let data = super::Brief {
            repos: paths
                .iter()
                .enumerate()
                .map(|(i, (name, _))| crate::brief::Repo {
                    name: name.clone(),
                    branch: format!("branch-{i}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };

        let lines =
            super::read_pr_lines_until(&paths, &data, Instant::now() - Duration::from_secs(1));

        let expected = vec![format!(
            "PR state: unknown ({})",
            crate::pr_status::SHARED_DEADLINE_REASON
        )];
        assert_eq!(lines.len(), paths.len());
        assert!(lines.iter().all(|lines| lines == &expected), "{lines:?}");
    }

    #[test]
    fn pr_readers_are_capped_overlapped_and_ordered() {
        #[derive(Default)]
        struct Gate {
            started: usize,
            active: usize,
            max_active: usize,
            release: bool,
        }

        let paths: Vec<_> = (0..8)
            .map(|i| std::path::PathBuf::from(format!("/checkout/{i}")))
            .collect();
        let branches: Vec<_> = (0..8).map(|i| format!("branch-{i}")).collect();
        let jobs: Vec<_> = paths
            .iter()
            .zip(&branches)
            .map(|(path, branch)| {
                (
                    path.as_path(),
                    crate::pr_status::Displayed {
                        branch: Some(branch.as_str()),
                        head: None,
                    },
                )
            })
            .collect();
        assert!(super::read_pr_lines_with(&jobs[..0], usize::MAX, |_, _| Vec::new()).is_empty());

        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let reader = {
            let gate = Arc::clone(&gate);
            move |path: &std::path::Path, displayed: crate::pr_status::Displayed| {
                let (lock, changed) = &*gate;
                let mut state = lock.lock().unwrap();
                state.started += 1;
                state.active += 1;
                state.max_active = state.max_active.max(state.active);
                if state.started == super::PR_READ_CONCURRENCY {
                    state.release = true;
                    changed.notify_all();
                }
                while !state.release {
                    let (next, wait) = changed.wait_timeout(state, Duration::from_secs(2)).unwrap();
                    state = next;
                    if wait.timed_out() && !state.release {
                        panic!("checkout readers did not overlap");
                    }
                }
                drop(state);

                let index: usize = displayed.branch.unwrap()[7..].parse().unwrap();
                let delay = if index < 4 { 40 - index as u64 * 10 } else { 5 };
                std::thread::sleep(Duration::from_millis(delay));
                let lines = vec![format!("{}:{}", path.display(), displayed.branch.unwrap())];
                lock.lock().unwrap().active -= 1;
                lines
            }
        };

        let lines = super::read_pr_lines_with(&jobs, usize::MAX, reader);

        let (lock, _) = &*gate;
        let state = lock.lock().unwrap();
        assert_eq!(state.started, paths.len());
        assert_eq!(state.max_active, super::PR_READ_CONCURRENCY);
        assert_eq!(state.active, 0);
        drop(state);
        let expected: Vec<Vec<String>> = paths
            .iter()
            .zip(&branches)
            .map(|(path, branch)| vec![format!("{}:{branch}", path.display())])
            .collect();
        assert_eq!(lines, expected);
    }

    #[test]
    fn saved_report_and_explicit_refresh_clear_pr_lines() {
        let mut state = super::State {
            data: Some(super::Brief::default()),
            pr_lines: vec![vec!["PR #12".into()]],
            ..Default::default()
        };
        state.finish_import(Ok(crate::linux::Laptop {
            host: "linux".into(),
            data: Default::default(),
            work: vec![],
        }));
        assert!(state.pr_lines.is_empty());

        state.data = Some(super::Brief::default());
        state.pr_lines = vec![vec!["PR #12".into()]];
        state.refresh();
        assert!(state.data.is_none());
        assert!(state.pr_lines.is_empty());
    }

    #[test]
    fn local_snapshot_refresh_keeps_express_data_and_pr_lines_paired() {
        let mut v = super::super::tests::view();
        v.brief.data = Some(super::Brief {
            stamp: "captured".into(),
            ..Default::default()
        });
        v.brief.pr_lines = vec![vec!["PR #12".into()]];
        let mut fresh = v.data.clone();
        fresh.events.remove(0);

        v.refresh(fresh);

        assert_eq!(
            v.brief.data.as_ref().map(|data| data.stamp.as_str()),
            Some("captured")
        );
        assert_eq!(v.brief.pr_lines, vec![vec!["PR #12".to_owned()]]);
    }

    #[test]
    fn a_blocker_marks_only_its_checkout_even_without_individual_gates() {
        use super::{Brief, Repo, Station, track};
        let mut b = Brief::default();
        let repo = Repo {
            name: "one".into(),
            branch: "topic".into(),
            proof: "proven".into(),
            ..Default::default()
        };
        b.blocked.push("two / topic: blocking review".into());
        b.blocked.push("one / topic-b: waiting for approval".into());
        assert!(!track(&b, &repo, true).1);
        b.blocked
            .push("one / topic: 2 commits behind the fetched base".into());
        assert!(track(&b, &repo, false).1);
        b.blocked[2] = "one / topic: blocking review · waiting for approval".into();
        let (gates, blocked) = track(&b, &repo, true);
        assert!(blocked);
        assert_eq!(gates[1], Station::Hold("Blocking"));
        assert_eq!(gates[2], Station::Hold("Needs you"));
    }

    #[test]
    fn a_passed_check_does_not_clear_a_stale_approval_or_unknown_review() {
        use super::{Station::*, stations};
        let mut r = crate::brief::Repo {
            proof: "proven".into(),
            approval: "stale".into(),
            ..Default::default()
        };
        assert_eq!(
            stations(&r, false),
            [Pass("Passed"), Unknown("Unknown"), Hold("Stale")]
        );
        r.approval.clear();
        assert_eq!(
            stations(&r, true),
            [Pass("Passed"), Unknown("Not saved"), Unknown("Not saved")]
        );
        r.proof = "failed".into();
        assert_eq!(stations(&r, true)[0], Hold("Failed"));
    }

    /// Owner choice (D05-L): partial and stale get their own Hold station
    /// labels — the ratified table recognizes them as distinct advisory
    /// reasons, and reusing "Pending" would say checks are still running.
    /// Unknown and unrecognized tokens stay Unknown.
    #[test]
    fn partial_and_stale_have_their_own_hold_station_and_unknown_tokens_stay_unknown() {
        use super::{Station::*, stations};
        let mut r = crate::brief::Repo::default();
        for (proof, station) in [
            ("pending", Hold("Pending")),
            ("partial", Hold("Partial")),
            ("stale", Hold("Stale")),
        ] {
            r.proof = proof.into();
            assert_eq!(stations(&r, false)[0], station, "{proof}");
        }
        for proof in ["unknown", "passed", "future-token"] {
            r.proof = proof.into();
            assert_eq!(stations(&r, false)[0], Unknown("Unknown"), "{proof}");
        }
    }

    #[test]
    fn follow_the_event_only_in_the_right_checkout() {
        let mut v = super::super::tests::view();
        let mut other = v.data.events[2].clone();
        other.repo = "beta".into();
        let id = other.id.clone();
        v.data.events.insert(0, other);
        v.query = "old search".into();
        v.history(true);
        v.switch(Tab::Briefing);
        v.open_event("alpha", &id);
        assert_eq!(v.selected, Some(3));
        assert!(v.cutoff.is_none());
        assert_eq!(v.repo.as_deref(), Some("alpha"));
    }
}
