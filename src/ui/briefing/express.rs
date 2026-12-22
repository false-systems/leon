use super::*;

// A decision and a blocker can describe the same approval. Only collapse
// that explicit relation; matching titles are not evidence of shared work.
struct Route {
    label: String,
    text: String,
    detail: String,
    status: &'static str,
}

fn routes(data: &Brief) -> Vec<Route> {
    let mut list = vec![];
    for (name, reason) in &data.decisions {
        let (source, text, status) = if let Some(branch) = name.strip_suffix("  /  Sykli") {
            (
                "Sykli".to_owned(),
                format!("{branch} needs approval."),
                "Approval",
            )
        } else {
            let place = name.split('/').next().unwrap_or(name).trim();
            (format!("Ohjaa   /   {place}"), reason.clone(), "Proposal")
        };
        list.push(Route {
            label: source,
            text,
            detail: format!("{name}\n{reason}"),
            status,
        });
    }
    for msg in &data.blocked {
        let mut text = msg.clone();
        if let Some((branch, reasons)) = msg.rsplit_once(": ")
            && data
                .decisions
                .iter()
                .any(|(name, _)| name.strip_suffix("  /  Sykli") == Some(branch))
        {
            let other: Vec<_> = reasons
                .split(" · ")
                .filter(|s| *s != "waiting for approval")
                .collect();
            if other.is_empty() {
                continue;
            }
            text = format!("{branch}: {}", other.join(" · "));
        }
        let detail = data
            .repos
            .iter()
            .find(|r| msg.starts_with(&format!("{} / {}: ", r.name, r.branch)))
            .and_then(|r| r.changes.first())
            .map_or_else(
                || msg.clone(),
                |c| format!("{msg}\nLatest change: {}", c.subject),
            );
        list.push(Route {
            label: "Sykli".into(),
            text,
            detail,
            status: "Blocked",
        });
    }
    list
}

fn preview(text: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((cut, _)) = clean.char_indices().nth(92) else {
        return clean;
    };
    let part = &clean[..cut];
    let end = part
        .rfind(". ")
        .map(|i| i + 1)
        .filter(|i| *i > 32)
        .or_else(|| part.rfind(' ').filter(|i| *i > 55))
        .unwrap_or(cut);
    format!("{}…", part[..end].trim_end_matches('.'))
}

const RED: u32 = 0xd64016;
fn route_line() -> Div {
    // One unresolved item, not an estimate of progress or elapsed time.
    div().h(px(50.)).flex_1().min_w_0().child(
        canvas(
            |_, _, _| (),
            |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let at = |x: f32, y: f32| bounds.origin + point(px(x), px(25. + y));
                let x = w * 0.81;
                let mut path = PathBuilder::stroke(px(12.));
                path.move_to(at(0., 0.));
                path.line_to(at(x, 0.));
                if let Ok(p) = path.build() {
                    window.paint_path(p, rgb(INK));
                }
                let mut stripe = PathBuilder::stroke(px(4.));
                let mut start = x + 29.;
                while start + 10. < w {
                    stripe.move_to(at(start, 6.));
                    stripe.line_to(at(start + 10., -6.));
                    start += 12.;
                }
                if let Ok(p) = stripe.build() {
                    window.paint_path(p, rgb(RULE));
                }
                window.paint_quad(
                    fill(
                        Bounds::new(at(x - 21., -21.), size(px(42.), px(42.))),
                        rgb(RED),
                    )
                    .corner_radii(px(21.)),
                );
                for d in [-7., 3.] {
                    window.paint_quad(fill(
                        Bounds::new(at(x + d, -9.), size(px(4.), px(18.))),
                        rgb(PAPER),
                    ));
                }
            },
        )
        .size_full(),
    )
}

pub(super) fn page(
    data: &Brief,
    partial: bool,
    linux: bool,
    state: &State,
    cx: &mut Context<Leon>,
) -> Div {
    let routes = routes(data);
    let mut page = col().flex_none().pt_6().gap_5();
    let Some(focus) = routes.get(state.route) else {
        let (heading, copy) = if partial {
            (
                "Partial picture.",
                "No decisions or blockers in the reports that loaded. Open notes to see what’s missing.",
            )
        } else {
            (
                "Nothing waiting.",
                "No pending decisions or checked-out blockers in this snapshot.",
            )
        };
        return page.child(
            row()
                .gap_6()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(title(heading).text_size(px(62.)))
                        .child(div().text_size(px(18.)).child(copy)),
                )
                .when(!data.repos.is_empty(), |d| {
                    d.child(
                        row()
                            .id("recent")
                            .cursor_pointer()
                            .px_6()
                            .py_4()
                            .bg(rgb(INK))
                            .hover(|s| s.bg(rgb(RUST)))
                            .child(
                                title("Recent changes  →")
                                    .text_size(px(18.))
                                    .text_color(rgb(PAPER)),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.brief.checkouts = true;
                                v.brief.select(Focus::Overview);
                                cx.notify();
                            })),
                    )
                }),
        );
    };
    let eyebrow = format!("{}    /    {}", focus.status.to_uppercase(), focus.label);
    page = page.child(label(eyebrow, RUST).text_size(px(15.))).child(
        title(preview(&focus.text))
            .line_height(px(58.))
            .text_size(px(50.)),
    );
    page = page.child(
        row()
            .gap_6()
            .flex_none()
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(row().w_full().h(px(50.)).child(route_line()))
                    .child(
                        row()
                            .relative()
                            .h(px(18.))
                            .child(label(
                                match focus.status {
                                    "Proposal" => "PROPOSED",
                                    "Approval" => "CHANGE RECORDED",
                                    _ => "BRANCH STATUS",
                                },
                                MUTED,
                            ))
                            .child(
                                label(
                                    if focus.status == "Blocked" {
                                        "ON HOLD"
                                    } else {
                                        "YOUR DECISION"
                                    },
                                    RUST,
                                )
                                .absolute()
                                .left(relative(0.71))
                                .w(relative(0.2))
                                .text_center(),
                            ),
                    ),
            )
            .child(
                row()
                    .id("inspect-route")
                    .bg(rgb(INK))
                    .hover(|s| s.bg(rgb(RUST)))
                    .cursor_pointer()
                    .px_6()
                    .py_4()
                    .child(
                        title(if state.expanded {
                            "Close details"
                        } else {
                            "Inspect  →"
                        })
                        .text_size(px(20.))
                        .text_color(rgb(PAPER)),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.brief.expanded = !v.brief.expanded;
                        cx.notify();
                    })),
            ),
    );
    if state.expanded {
        let instruction = if focus.status == "Proposal" {
            "Review the full proposal with ohjaa review."
        } else {
            "Check this branch and revision with sykli status."
        };
        page = page.child(
            col()
                .bg(rgb(0xe9e2d3))
                .p_5()
                .gap_3()
                .child(div().text_size(px(18.)).child(focus.detail.clone()))
                .child(title(format!(
                    "{}{}",
                    if linux { "On the Linux laptop: " } else { "" },
                    instruction
                ))),
        );
    }
    if routes.len() > 1 {
        page = page.child(label("ALSO WAITING", MUTED).mt_6());
        let mut list = col().flex_none().border_t_1().border_color(rgb(INK));
        for (i, item) in routes.iter().enumerate().filter(|(i, _)| *i != state.route) {
            list = list.child(
                row()
                    .id(("route", i))
                    .gap_5()
                    .py_4()
                    .border_b_1()
                    .border_color(rgb(RULE))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0xe4ddca)))
                    .child(label(item.status, RUST).text_size(px(14.)).w(px(90.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(21.))
                            .truncate()
                            .child(item.text.clone()),
                    )
                    .child(
                        label(item.label.clone(), MUTED)
                            .max_w(relative(0.20))
                            .truncate(),
                    )
                    .child(title("→").text_size(px(22.)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.brief.route = i;
                        v.brief.expanded = false;
                        v.brief.details = false;
                        v.brief.scroll.set_offset(Point::default());
                        cx.notify();
                    })),
            );
        }
        page = page.child(list);
    }
    page
}

#[cfg(test)]
mod tests {
    use super::{Brief, routes};
    #[test]
    fn one_approval_one_track_but_keep_other_failures_and_unrelated_branches() {
        let mut data = Brief::default();
        data.decisions
            .push(("a / work  /  Sykli".into(), "Approval required".into()));
        data.blocked.push("a / work: waiting for approval".into());
        data.blocked.push("b / work: waiting for approval".into());
        assert_eq!(routes(&data).len(), 2);
        data.decisions
            .push(("c: demo / dev  /  Sykli".into(), "Approval required".into()));
        data.blocked
            .push("c: demo / dev: waiting for approval".into());
        assert_eq!(routes(&data).len(), 3);
        data.blocked[0] = "a / work: checks failed · waiting for approval".into();
        let result = routes(&data);
        assert!(result.iter().any(|r| r.text == "a / work: checks failed"));
        assert!(
            result
                .iter()
                .any(|r| r.text == "b / work: waiting for approval")
        );
    }
}
