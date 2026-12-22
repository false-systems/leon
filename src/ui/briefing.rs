use super::*;
use crate::brief::{Brief, Repo};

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

mod rail;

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
    Decision(usize),
}

#[derive(Default)]
pub(super) struct State {
    data: Option<Brief>,
    loading: bool,
    details: bool,
    focus: Focus,
    scroll: ScrollHandle,
    laptop: Option<crate::linux::Laptop>,
    show_linux: bool,
    error: Option<String>,
}

impl State {
    fn finish_import(&mut self, result: Result<crate::linux::Laptop, String>) {
        match result {
            Ok(laptop) => {
                self.laptop = Some(laptop);
                self.show_linux = true;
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

    fn reset(&mut self) {
        self.error = None;
        self.select(Focus::Overview);
    }

    pub(super) fn refresh(&mut self) {
        self.reset();
        self.show_linux = false;
        if !self.loading {
            self.data = None;
        }
    }
}

impl<F> Leon<F> {
    fn open_history(&mut self, repo: &str, commit: &str, tip: Option<&str>) {
        self.switch(Tab::All);
        self.repo = Some(repo.to_owned());
        self.reset_filter();
        let find = |id: &str| {
            self.data
                .events
                .iter()
                .position(|e| e.repo == repo && !id.is_empty() && e.commit == id)
        };
        if let Some(i) = find(commit).or_else(|| tip.and_then(find)) {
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
                    let data = cx
                        .background_executor()
                        .spawn(async move { Brief::read(&paths) })
                        .await;
                    let _ = weak.update(cx, |v, cx| {
                        v.brief.data = Some(data);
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
        let source = imported.map_or("THIS MAC ONLY".to_owned(), |l| {
            format!("LINUX  /  {}  /  SAVED REPORT", l.host)
        });
        let history_warnings: &[String] = if linux { &[] } else { &self.warnings };
        let missing = !linux
            && self
                .data
                .incomplete
                .iter()
                .any(|r| r != "Ohjaa home" && !data.repos.iter().any(|repo| repo.name == *r));
        let partial = !data.warnings.is_empty() || missing;
        let n = data.decisions.len();
        let focus = self.brief.focus;
        let selected = match focus {
            Focus::Checkout(i) => data.repos.get(i),
            _ => None,
        };
        let decision = match focus {
            Focus::Decision(i) => data.decisions.get(i),
            _ => None,
        };
        let (eyebrow, headline, summary, action) = if let Some(repo) = selected {
            let branch = if repo.branch.is_empty() {
                "Branch unavailable"
            } else {
                &repo.branch
            };
            let change = repo.changes.first().map_or_else(
                || "Git history unavailable".to_string(),
                |c| c.subject.clone(),
            );
            (
                format!("CHECKOUT   /   {branch}"),
                repo.name.clone(),
                change,
                Focus::Overview,
            )
        } else if let Some((name, reason)) = decision {
            (
                name.clone(),
                "Your decision".into(),
                reason.clone(),
                Focus::Overview,
            )
        } else if let Some((name, reason)) = data.decisions.first() {
            let count = if partial {
                format!("At least {n}")
            } else {
                n.to_string()
            };
            let headline = if n == 1 && !partial && name.ends_with("  /  Sykli") {
                "Approval needed".to_owned()
            } else if n == 1 {
                format!("{count} decision")
            } else {
                format!("{count} decisions")
            };
            (
                format!("NEEDS YOU    /    {name}"),
                headline,
                reason.clone(),
                Focus::Decision(0),
            )
        } else if let Some(issue) = data.blocked.first() {
            (
                "CHECKED-OUT WORK".into(),
                "Work is blocked".into(),
                issue.clone(),
                Focus::Overview,
            )
        } else if partial || data.repos.is_empty() {
            (
                "SOURCE NOTES".into(),
                "Partial picture".into(),
                "Some reports are incomplete. Check the source notes before acting.".into(),
                Focus::Overview,
            )
        } else {
            (
                "CHECKED-OUT WORK".into(),
                "No blockers reported".into(),
                "No pending decisions in this snapshot. Select a track to inspect recent changes."
                    .into(),
                Focus::Overview,
            )
        };
        let mut header = row()
            .flex_none()
            .gap_3()
            .child(
                label(format!("{source}   /   {}", data.stamp), MUTED)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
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
                if linux { "THIS MAC" } else { "REFRESH" },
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
            header = header.child(label("NOT LIVE", RUST));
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
        let mut hero = row().flex_none().gap_6().child(
            col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(label(eyebrow, RUST).text_size(px(13.)))
                .child(
                    row()
                        .items_end()
                        .child(
                            title(headline)
                                .text_size(px(66.))
                                .line_height(px(78.))
                                .min_w_0()
                                .truncate(),
                        )
                        .child(
                            div()
                                .rounded_full()
                                .bg(rgb(0xd64016))
                                .size(px(13.))
                                .mb(px(14.))
                                .ml_1()
                                .flex_none(),
                        ),
                )
                .child(div().text_size(px(19.)).child(summary)),
        );
        if focus != Focus::Overview || action != Focus::Overview {
            hero = hero.child(
                row()
                    .id("brief-action")
                    .cursor_pointer()
                    .flex_none()
                    .bg(rgb(INK))
                    .hover(|d| d.bg(rgb(RUST)))
                    .px_6()
                    .py_4()
                    .child(
                        title(if action == Focus::Overview {
                            "Back to overview"
                        } else {
                            "Inspect decision  →"
                        })
                        .text_color(rgb(PAPER))
                        .text_size(px(18.)),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.brief.select(action);
                        cx.notify();
                    })),
            );
        }
        body = body.child(hero.pb_2());
        if let Some((name, _)) = decision {
            let help = if name.ends_with("  /  Sykli") {
                "Run sykli status in the checkout to verify the branch and revision before approving."
            } else {
                "Run ohjaa review to inspect the full proposal and accept or reject it."
            };
            body = body.child(
                title(format!(
                    "{}{}",
                    if linux { "On the Linux laptop: " } else { "" },
                    help
                ))
                .flex_none(),
            );
        }
        if linux {
            body = body.child(
                label(
                    "SAVED REPORT    /    TIMELINE AND KNOWLEDGE STAY ON THIS MAC",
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
                let tip = change.merged_tip.clone();
                let matched = !linux
                    && self.data.events.iter().any(|e| {
                        e.repo == name && (e.commit == id || tip.as_ref() == Some(&e.commit))
                    });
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
                if matched {
                    body = body.child(
                        line.id(("change", 3 * i + j))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xe4ddca)))
                            .child(label("EVENTS  →", RUST))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_history(&name, &id, tip.as_deref());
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
                        ),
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
        if n > 0 {
            body = body.child(section("Needs you"));
            for (i, (name, reason)) in data.decisions.iter().enumerate() {
                body = body.child(
                    row()
                        .id(("decision", i))
                        .gap_4()
                        .flex_none()
                        .py_2()
                        .cursor_pointer()
                        .border_b_1()
                        .border_color(rgb(RULE))
                        .hover(|d| d.bg(rgb(0xe4ddca)))
                        .child(label(format!("{:02}", i + 1), RUST))
                        .child(
                            div()
                                .text_size(px(18.))
                                .flex_1()
                                .min_w_0()
                                .child(reason.clone()),
                        )
                        .child(label(name.clone(), MUTED).w(relative(0.30)))
                        .child(label("INSPECT  →", RUST))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.brief.select(Focus::Decision(i));
                            cx.notify();
                        })),
                );
            }
        } else if partial {
            body = body.child(label("DECISION COVERAGE INCOMPLETE", RUST).flex_none());
        }
        col().flex_1().min_h_0().child(header.mx_8()).child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::Tab;

    #[test]
    fn failed_import_reveals_error_above_previous_report() {
        let mut state = super::State::default();
        state.finish_import(Ok(crate::linux::Laptop {
            host: "old".into(),
            data: Default::default(),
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

    #[test]
    fn follow_the_merged_tip_only_in_the_right_checkout() {
        let mut v = super::super::tests::view();
        let mut other = v.data.events[2].clone();
        other.repo = "beta".into();
        let commit = other.commit.clone();
        v.data.events.insert(0, other);
        v.query = "old search".into();
        v.history(true);
        v.switch(Tab::Briefing);
        v.open_history("alpha", "merge", Some(&commit));
        assert_eq!(v.selected, Some(3));
        assert!(v.cutoff.is_none());
        assert_eq!(v.repo.as_deref(), Some("alpha"));
    }
}
