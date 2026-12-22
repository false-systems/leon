use super::*;
use crate::brief::Brief;

#[derive(Default)]
pub(super) struct State {
    data: Option<Brief>,
    loading: bool,
    details: bool,
    laptop: Option<crate::linux::Laptop>,
    show_linux: bool,
    error: Option<String>,
}

impl State {
    pub(super) fn refresh(&mut self) {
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
                match result {
                    Ok(laptop) => {
                        v.brief.error = None;
                        v.brief.laptop = Some(laptop);
                        v.brief.show_linux = true;
                        v.brief.details = false;
                    }
                    Err(msg) => v.brief.error = Some(msg),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn briefing(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(data) = &self.brief.data else {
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
                .child(label(
                    "The timeline is available while reports load.",
                    MUTED,
                ));
        };
        let imported = self.brief.laptop.as_ref().filter(|_| self.brief.show_linux);
        let linux = imported.is_some();
        let data = imported.map_or(data, |l| &l.data);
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
        let headline = match n {
            0 if partial => "Decision coverage is incomplete".to_string(),
            _ if partial => format!(
                "At least {n} {} to review",
                if n == 1 { "decision" } else { "decisions" }
            ),
            0 => "No decisions waiting".to_string(),
            1 => "1 decision to review".to_string(),
            _ => format!("{n} decisions to review"),
        };
        let banner = row()
            .px_6()
            .py_4()
            .gap_4()
            .bg(rgb(INK))
            .flex_none()
            .child(
                col()
                    .flex_1()
                    .gap_1()
                    .child(label(
                        format!(
                            "{source}    /    {}    /    {}",
                            data.stamp,
                            if partial {
                                "PARTIAL  ·  SEE SOURCE NOTES"
                            } else if linux {
                                "NOT LIVE"
                            } else {
                                "LOCAL SNAPSHOT"
                            }
                        ),
                        OCHRE,
                    ))
                    .child(title(headline).text_size(px(29.)).text_color(rgb(PAPER))),
            )
            .child(
                row()
                    .bg(rgb(PAPER))
                    .child(button(
                        "update",
                        if linux { "THIS MAC" } else { "REFRESH" },
                        false,
                        cx,
                        |s| s.brief.refresh(),
                    ))
                    .when(self.brief.laptop.is_some() && !linux, |r| {
                        r.child(button("linux", "LINUX", false, cx, |s| {
                            s.brief.show_linux = true
                        }))
                    })
                    .child(
                        row()
                            .id("open-linux")
                            .cursor_pointer()
                            .px_3()
                            .h(px(32.))
                            .hover(|s| s.bg(rgb(0xe4ddca)))
                            .child(label("OPEN LINUX REPORT…", RUST))
                            .on_click(cx.listener(Self::choose_linux)),
                    ),
            );
        let mut changes = col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(section("What changed"))
            .child(label("LATEST 3 COMMITS PER CHECKOUT   /   UTC", MUTED))
            .child(div().text_color(rgb(MUTED)).child(if linux {"Saved on the Linux laptop. Open a newer report to update it. Timeline and Knowledge stay on this Mac."} else {"Git can include changes from either laptop. Open a Linux report for the other laptop’s local work."}));
        for (i, repo) in data.repos.iter().enumerate() {
            let status = if repo.proof.is_empty() {
                "unknown"
            } else {
                &repo.proof
            };
            let mut item = col()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(rgb(RULE))
                .flex_none()
                .child(
                    row()
                        .gap_3()
                        .child(title(repo.name.clone()).text_size(px(18.)))
                        .child(label(repo.branch.clone(), MUTED).truncate())
                        .child(div().flex_1())
                        .child(label(
                            format!("PROOF  /  {}", status.to_uppercase()),
                            if status == "proven" { 0x335743 } else { RUST },
                        )),
                );
            for (j, change) in repo.changes.iter().enumerate() {
                let name = repo.name.clone();
                let id = change.id.clone();
                let tip = change.merged_tip.clone();
                let matched =
                    self.data.events.iter().any(|e| {
                        e.repo == name && (e.commit == id || tip.as_ref() == Some(&e.commit))
                    });
                let mut line = row()
                    .gap_3()
                    .py_1()
                    .child(label(change.stamp.clone(), MUTED).flex_none())
                    .child(
                        div()
                            .text_size(px(15.))
                            .flex_1()
                            .min_w_0()
                            .child(change.subject.clone()),
                    );
                if matched && !linux {
                    line = line.child(label("EVENTS  →", RUST));
                    item = item.child(
                        line.id(("change", 3 * i + j))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xe4ddca)))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_history(&name, &id, tip.as_deref());
                                cx.notify();
                            })),
                    );
                } else {
                    item = item.child(line);
                }
            }
            if repo.changes.is_empty() {
                item = item.child(title("Git history unavailable"));
            }
            changes = changes.child(item);
        }
        let mut next = col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(section("What’s blocked"));
        if data.blocked.is_empty() {
            let summary = if missing
                || data.repos.is_empty()
                || data.repos.iter().any(|r| !r.status_known)
            {
                let proven = data.repos.iter().filter(|r| r.proof == "proven").count();
                if proven > 0 {
                    format!(
                        "{proven} checked-out branches have passing proof. Branch reports are partial; see source notes."
                    )
                } else {
                    "Checked-out branch status incomplete. See source notes.".into()
                }
            } else {
                "No reported blocker on the checked-out branches.".into()
            };
            next = next.child(title(summary));
        }
        for issue in &data.blocked {
            next = next.child(title(issue.clone()).text_color(rgb(RUST)));
        }
        next = next.child(section("Needs you")).child(label(
            "BRANCH APPROVALS   /   MACHINE-WIDE OHJAA QUEUE",
            MUTED,
        ));
        for (name, reason) in &data.decisions {
            next = next.child(
                col()
                    .gap_1()
                    .border_l_2()
                    .border_color(rgb(OXIDE))
                    .pl_3()
                    .flex_none()
                    .child(label(name.clone(), RUST))
                    .child(div().text_size(px(15.)).child(reason.clone())),
            );
        }
        if n == 0 {
            next = next.child(title(if partial {
                "Some sources could not be read."
            } else {
                "No pending approval or proposal."
            }));
        }
        next = next.child(label(
            "INSPECT WITH  sykli status   /   DECIDE WITH  ohjaa review",
            MUTED,
        ));
        let mut page = col().flex_1().min_h_0().child(banner);
        if let Some(msg) = &self.brief.error {
            page = page.child(
                title(format!("Linux report not loaded: {msg}"))
                    .p_3()
                    .text_color(rgb(RUST)),
            );
        }
        let mut body = col()
            .id(("brief-content", usize::from(linux)))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_6()
            .gap_3()
            .child(
                row()
                    .items_start()
                    .flex_none()
                    .gap_8()
                    .child(changes)
                    .child(next),
            );
        if partial || !data.other.is_empty() || !history_warnings.is_empty() {
            let caption = if self.brief.details {
                "HIDE OTHER BRANCHES & SOURCE NOTES"
            } else {
                "SHOW OTHER BRANCHES & SOURCE NOTES"
            };
            body =
                body.child(
                    row().child(button("details", caption, self.brief.details, cx, |s| {
                        s.brief.details = !s.brief.details
                    })),
                );
            if self.brief.details {
                for msg in data
                    .other
                    .iter()
                    .chain(&data.warnings)
                    .chain(history_warnings)
                {
                    body = body.child(div().flex_none().child(msg.clone()));
                }
            }
        }
        page = page.child(body);
        page
    }
}

#[cfg(test)]
mod tests {
    use super::Tab;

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
