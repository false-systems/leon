use super::*;

pub(super) fn fields(e: &Event) -> [(&'static str, &String); 12] {
    [
        ("CHECKOUT", &e.repo),
        ("SOURCE", &e.source),
        ("DETAIL", &e.detail),
        ("AGENT", &e.agent),
        ("WORK ID", &e.work),
        ("OPERATION", &e.operation),
        ("SESSION", &e.session),
        ("COMMIT", &e.commit),
        ("TREE", &e.tree),
        ("RUN", &e.run),
        ("EVENT ID", &e.id),
        ("PARENT ID", &e.parent),
    ]
}

impl<F> Leon<F> {
    pub(super) fn append_search(&mut self, input: &str) {
        let remaining = 128usize.saturating_sub(self.query.chars().count());
        self.query.extend(
            input
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .flat_map(char::to_lowercase)
                .take(remaining),
        );
        self.reset_filter();
    }

    pub(super) fn copy_text(&self) -> Option<String> {
        match self.tab {
            Tab::Live => return self.live_text(),
            Tab::Briefing | Tab::Library => return None,
            _ => {}
        }
        let e = self.data.events.get(self.selected?)?;
        let mut lines = vec![format!("{} · {} · {}", e.kind, e.status, e.at.to_rfc3339())];
        if let Some(subject) = self.data.subjects.get(e) {
            lines.push(subject.to_owned());
        }
        for (name, value) in fields(e) {
            if !value.is_empty() {
                lines.push(format!("{name}: {value}"));
            }
        }
        Some(lines.join("\n"))
    }
}

impl Leon {
    pub(super) fn copy_current(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.copy_text() {
            self.write_copy(text, cx);
        } else if self.tab == Tab::Live {
            self.feedback("NOTHING TO COPY", cx);
        }
    }

    pub(super) fn write_copy(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.feedback("COPIED", cx);
    }

    fn feedback(&mut self, msg: &'static str, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.copied = Some((at, msg));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            Timer::after(Duration::from_millis(1500)).await;
            let _ = weak.update(cx, |v, cx| {
                if v.copied == Some((at, msg)) {
                    v.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(super) fn copy_button(
    caption: &'static str,
    feedback: Option<(Instant, &'static str)>,
    cx: &mut Context<Leon>,
) -> Stateful<Div> {
    row()
        .id("copy-current")
        .h(px(32.))
        .px_2()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0xe4ddca)))
        .child(label(
            feedback.map_or_else(
                || format!("{caption} {SHORTCUT}C"),
                |(_, msg)| msg.to_owned(),
            ),
            RUST,
        ))
        .on_click(cx.listener(|v, _, _, cx| v.copy_current(cx)))
}
