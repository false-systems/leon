use super::*;
use crate::event::short;

impl Leon {
    pub(super) fn story(
        &self,
        i: usize,
        mut edges: Vec<(usize, Link)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let e = &self.data.events[i];
        let signal = if e.problem() { 0xff9269 } else { OCHRE };
        let mut page = col()
            .id(("story-page", i))
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .gap_3()
            .child(label(
                format!(
                    "{}    /    {}    /    {} UTC",
                    e.repo,
                    e.source.to_uppercase(),
                    e.at.format("%d %b  %H:%M:%S")
                ),
                signal,
            ))
            .child(title(e.headline()).text_size(px(29.)).flex_none());
        if let Some(subject) = self.data.subjects.get(e) {
            page = page.child(
                title(subject.to_owned())
                    .text_size(px(19.))
                    .text_color(rgb(OCHRE))
                    .flex_none(),
            );
        } else if !e.commit.is_empty() {
            page = page.child(label(
                format!("{}  /  Local commit title unavailable", short(&e.commit)),
                RULE,
            ));
        } else if e.source == "ohjaa" {
            page = page.child(title(e.detail.replace('-', " ")).text_color(rgb(OCHRE)));
        }
        page = page.child(
            div()
                .text_size(px(16.))
                .text_color(rgb(0xd8d3c7))
                .child(e.explanation())
                .flex_none(),
        );
        if let Some(summary) = self.related_outcome(i, &edges) {
            page = page.child(
                div()
                    .text_size(px(16.))
                    .text_color(rgb(OCHRE))
                    .child(summary)
                    .flex_none(),
            );
        }
        let shared = edges
            .iter()
            .any(|(_, link)| matches!(link, Link::Shared(_)));
        page = page.child(
            row()
                .mt_3()
                .pt_3()
                .border_t_1()
                .border_color(rgb(PATINA))
                .child(label(self.connection_title(edges.len()), OCHRE)),
        );
        if edges.is_empty() {
            return page.child(title(if self.partial_links() {
                "Some links are unavailable. Open Partial for details."
            } else {
                "No other retained event names this event or shares an identifier with it."
            }));
        }
        if shared {
            page = page.child(
                div()
                    .text_color(rgb(RULE))
                    .child("Matching IDs show shared context, not which event caused another."),
            );
        }
        edges.sort_by_key(|(j, _)| self.data.events[*j].at);
        for (j, link) in edges {
            let other = &self.data.events[j];
            let mut item = col()
                .id(("related", j))
                .flex_none()
                .gap_1()
                .p_3()
                .border_l_2()
                .border_color(rgb(if other.problem() { OXIDE } else { PATINA }))
                .bg(rgb(0x23241f))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x34362e)).border_color(rgb(OCHRE)))
                .child(
                    row()
                        .justify_between()
                        .child(label(
                            format!(
                                "{}    /    {}",
                                other.at.format("%d %b  %H:%M:%S"),
                                other.source.to_uppercase()
                            ),
                            RULE,
                        ))
                        .child(label("OPEN  →", OCHRE)),
                )
                .child(title(other.headline()).text_size(px(17.)))
                .child(label(link.reason(other), OCHRE));
            if let Some(subject) = self
                .data
                .subjects
                .get(other)
                .filter(|_| other.commit != e.commit)
            {
                item = item.child(div().text_size(px(15.)).child(subject.to_owned()));
            }
            page = page.child(item.on_click(cx.listener(move |s, _, _, cx| {
                s.follow(j);
                cx.notify();
            })));
        }
        page
    }

    pub(super) fn knowledge_tabs(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        row()
            .id("knowledge-tabs")
            .overflow_x_scroll()
            .gap_2()
            .h(px(46.))
            .flex_none()
            .px_3()
            .border_b_1()
            .border_color(rgb(RULE))
            .child(button(
                "current",
                "CURRENT",
                self.tab == Tab::Library,
                cx,
                |s| s.switch(Tab::Library),
            ))
            .child(button(
                "past",
                "EVENT HISTORY",
                self.tab == Tab::Knowledge,
                cx,
                |s| s.switch(Tab::Knowledge),
            ))
    }

    pub(super) fn knowledge(&mut self, cx: &mut Context<Self>) -> Div {
        let mut tabs = self.knowledge_tabs(cx);
        let library = &mut self.library;
        let mut body = col().flex_1().min_h_0();
        for (i, (name, _)) in library.checkouts.iter().enumerate() {
            tabs = tabs.child(button(
                ("scope", i),
                name.clone(),
                i == library.index,
                cx,
                move |s| {
                    s.library.index = i;
                    s.library.invalidate();
                },
            ));
        }
        tabs = tabs
            .child(div().flex_1())
            .child(button("reload", "REFRESH", false, cx, |s| {
                s.library.invalidate()
            }));
        body = body.child(tabs);
        let Some((repo, path)) = library.checkouts.get(library.index) else {
            return body.child(
                div()
                    .p_5()
                    .child("No readable checkout. Open a Git checkout to list its knowledge."),
            );
        };
        let Some(report) = &library.report else {
            if !library.loading {
                library.loading = true;
                let path = path.clone();
                let index = library.index;
                cx.spawn(async move |weak, cx| {
                    let report = cx
                        .background_executor()
                        .spawn(async move { Report::read(&path) })
                        .await;
                    let _ = weak.update(cx, |v, cx| {
                        v.library.finish(index, report);
                        cx.notify();
                    });
                })
                .detach();
            }
            return body.child(
                div()
                    .p_5()
                    .child(format!("Reading Ohjaa knowledge for {repo}…")),
            );
        };
        let mut page = col()
            .id(("notes", library.index))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_8()
            .py_5()
            .gap_4();
        let notes: Vec<_> = report
            .notes
            .iter()
            .filter(|n| n.matches(&self.query))
            .collect();
        let count = if report.warnings.is_empty() {
            format!("{} ENTRIES", notes.len())
        } else {
            "PARTIAL COVERAGE".into()
        };
        let search = if self.searching || !self.query.is_empty() {
            format!(
                "FIND  /  {}{}",
                self.query,
                if self.searching { "▏" } else { "" }
            )
        } else {
            "OHJAA   /   FIRST LINE OF EACH ENTRY".into()
        };
        page = page.child(
            col()
                .bg(rgb(INK))
                .p_5()
                .gap_2()
                .flex_none()
                .child(label(format!("{count}     ·     {search}"), OCHRE))
                .child(
                    title(format!("What applies in {repo}"))
                        .text_size(px(28.))
                        .text_color(rgb(PAPER)),
                ),
        );
        for warning in &report.warnings {
            page = page.child(
                div()
                    .text_color(rgb(RUST))
                    .child(warning.clone())
                    .flex_none(),
            );
        }
        if notes.is_empty() {
            page = page.child(title(if !report.warnings.is_empty() {
                "No matching entries available. Check the warnings above."
            } else if self.query.is_empty() {
                "Ohjaa lists no current knowledge here."
            } else {
                "No matches. Press Esc to clear search."
            }));
        }
        for note in notes {
            page = page.child(
                row()
                    .flex_none()
                    .items_start()
                    .border_b_1()
                    .border_color(rgb(RULE))
                    .pb_4()
                    .gap_5()
                    .child(
                        col()
                            .w(px(150.))
                            .gap_1()
                            .child(label(note.kind.to_uppercase(), RUST))
                            .child(label(format!("{}  /  {}", note.scope, note.date), MUTED)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(title(note.id.replace('-', " ")).text_size(px(18.)))
                            .child(div().text_size(px(16.)).child(note.body.clone()))
                            .children(note.standing.clone().map(|s| label(s, MUTED))),
                    ),
            );
        }
        body.child(page)
    }
}
