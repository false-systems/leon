use super::*;
use route::{STOCK, Step};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui) enum Key {
    Latest,
    Start,
    Task,
    Record(String, String),
    Tool(u64, i64, Tools),
    Context(String, String),
}

impl Key {
    pub(super) fn of(s: Step<'_>) -> Self {
        match s {
            Step::Record(e) => Self::Record(e.repo.clone(), e.id.clone()),
            Step::Tool(t, _) => Self::Tool(t.id, t.first, t.tools),
            Step::Context(t) => Self::Context(t.repo.clone(), t.commit.clone()),
        }
    }
    fn matches(&self, s: Step<'_>) -> bool {
        match (self, s) {
            (Self::Record(repo, id), Step::Record(e)) => repo == &e.repo && id == &e.id,
            (Self::Tool(id, at, name), Step::Tool(t, _)) => {
                *id == t.id && *at == t.first && *name == t.tools
            }
            (Self::Context(repo, commit), Step::Context(t)) => {
                *repo == t.repo && *commit == t.commit
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
pub(in crate::ui) struct Drill {
    id: String,
    since: i64,
    task: String,
    declared: bool,
    key: Key,
    scroll: ScrollHandle,
}

impl Drill {
    pub(super) fn new(id: &str, w: &Worker, key: Key) -> Self {
        Self {
            id: id.into(),
            since: w.task_since,
            task: w.task.clone(),
            declared: w.declared,
            key,
            scroll: ScrollHandle::new(),
        }
    }
    fn worker<'a>(&self, b: &'a Board) -> Option<&'a Worker> {
        b.rows.get(&self.id).filter(|w| {
            w.task_since == self.since && w.task == self.task && w.declared == self.declared
        })
    }

    fn resolve<'a>(&self, steps: &[Step<'a>]) -> (Self, Option<Step<'a>>) {
        let mut focus = self.clone();
        let picked = if self.key == Key::Latest {
            let picked = steps.last().copied();
            focus.key = picked.map_or(Key::Latest, Key::of);
            picked
        } else {
            steps.iter().copied().find(|s| focus.key.matches(*s))
        };
        (focus, picked)
    }
}

fn diagnostic_lines(board: &Board, has_incomplete: bool, scan_label: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if !board.gaps.is_empty() || has_incomplete {
        lines.push(scan_label.to_owned());
    }
    lines.extend(board.process_diagnostics().map(str::to_owned));
    lines
}

impl<F> Leon<F> {
    pub(in crate::ui) fn live_text(&self) -> Option<String> {
        let board = self.board.as_ref()?;
        let data = board.live_data(&self.data);
        let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp();
        let agent = |w: &Worker, id: &str| {
            let mut text = format!("{} · {}", w.agent, task_row(w, id, data));
            if !w.declared && w.task != "No task declared" {
                text.push_str(&format!("\nSession: {}", w.task));
            }
            if w.git_partial {
                text.push('\n');
                text.push_str(git::PARTIAL);
            } else if w.no_repo_declared() {
                text.push_str("\nNo repo declared");
            }
            for checkout in git::ordered(&w.git) {
                text.push_str(&format!("\nGit now (in scope): {}", checkout.description()));
            }
            text
        };
        let mut lines = Vec::new();
        if let Some(d) = &self.drill {
            let w = d.worker(board)?;
            let steps = route::steps(w, &d.id, data);
            let (focus, picked) = d.resolve(&steps);
            if picked.is_none() && !matches!(focus.key, Key::Task | Key::Start | Key::Latest) {
                return None;
            }
            let (source, headline, note) = ticket_text(w, &focus, picked, data, now, &steps);
            lines.push(agent(w, &d.id));
            lines.push(source);
            if focus.key != Key::Task {
                lines.push(headline);
            }
            if !note.is_empty() {
                lines.push(note);
            }
            match picked {
                Some(Step::Record(e)) => {
                    if !e.commit.is_empty() {
                        lines.push(format!("Commit: {}", e.commit));
                    }
                    if !e.run.is_empty() {
                        lines.push(format!("Run: {}", e.run));
                    }
                    if let Some(rows) = self.checks.for_event(e) {
                        lines.extend(rows.iter().map(|(name, state)| format!("{name}: {state}")));
                    }
                }
                Some(Step::Context(t)) => lines.push(format!(
                    "Checkout only · not attributed to agent: {}",
                    t.commit
                )),
                _ => {}
            }
        } else {
            for (id, w) in board.ordered() {
                let steps = route::steps(w, id, data);
                let (step, status) = route::progress(&steps, data, now);
                lines.push(format!("{}\n{} · {step}", agent(w, id), w.state));
                if !status.is_empty() {
                    lines.push(status);
                }
            }
        }
        lines.extend(diagnostic_lines(
            board,
            !self.data.incomplete.is_empty(),
            "Partial coverage · missing sources",
        ));
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub(in crate::ui) fn route_key(&mut self, key: &str) -> bool {
        if key == "escape" || key == "l" {
            self.drill = None;
            return true;
        }
        let Some(board) = &self.board else {
            return false;
        };
        match key {
            "enter" | "left" | "right" => {
                let rows = board.ordered();
                if rows.is_empty() {
                    return false;
                }
                let pos = self
                    .drill
                    .as_ref()
                    .and_then(|d| rows.iter().position(|(id, _)| **id == d.id));
                let i = match (key, pos) {
                    ("left", Some(i)) => (i + rows.len() - 1) % rows.len(),
                    ("right", Some(i)) => (i + 1) % rows.len(),
                    (_, Some(i)) => i,
                    _ => 0,
                };
                let (id, w) = rows[i];
                self.drill = Some(Drill::new(id, w, Key::Latest));
            }
            "up" | "down" => {
                let Some(d) = &mut self.drill else {
                    return false;
                };
                let Some(w) = d.worker(board) else {
                    return false;
                };
                let steps = route::steps(w, &d.id, board.live_data(&self.data));
                let keys: Vec<_> = steps
                    .iter()
                    .rev()
                    .copied()
                    .map(Key::of)
                    .chain([Key::Task, Key::Start])
                    .collect();
                let current = if d.key == Key::Latest && !steps.is_empty() {
                    Some(0)
                } else {
                    keys.iter().position(|k| k == &d.key)
                };
                let next = match current {
                    Some(i) if key == "up" => i.saturating_sub(1),
                    Some(i) => (i + 1).min(keys.len() - 1),
                    None => 0,
                };
                d.key = keys[next].clone();
                d.scroll.scroll_to_item(next);
            }
            _ => return false,
        }
        true
    }
    fn open_record(&mut self, d: &Drill) {
        let Some(w) = self.board.as_ref().and_then(|b| d.worker(b)) else {
            return;
        };
        if let Some(i) = self.data.events.iter().position(|e| {
            e.operation == d.id
                && e.at.timestamp() >= w.task_since
                && d.key.matches(Step::Record(e))
        }) {
            self.switch(Tab::All);
            self.follow(i);
        }
    }
}

pub(super) fn stamp(time: i64) -> String {
    chrono::DateTime::from_timestamp(time, 0)
        .map(|t| t.format("%d %b  %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Time unavailable".into())
}

// Compare like with like. A new review is not a check result, nor does
// a check on a different commit explain what happened to this one.
fn later_result<'a>(event: &Event, data: &'a Snapshot) -> Option<&'a Event> {
    if event.operation.is_empty()
        || !matches!(event.kind.as_str(), "check.finished" | "review.verdict")
    {
        return None;
    }
    let mut later = data.events.iter().filter(|e| {
        e.repo == event.repo
            && e.operation == event.operation
            && e.kind == event.kind
            && e.at > event.at
            && e.commit == event.commit
            && e.tree == event.tree
            // Sykli review detail holds the full base revision (see raw.rs).
            && (event.kind != "review.verdict"
                || (!event.detail.is_empty() && e.detail == event.detail))
            && (!event.commit.is_empty() || !event.tree.is_empty())
    });
    let first = later.next()?;
    if later.any(|e| e.at == first.at && e.status != first.status) {
        return None;
    }
    Some(first)
}

// A magnified version of the signal at the selected stop. Never put a
// pass mark on a sampled process, a commit link, or a scoped Git tip.
fn signal(step: Option<Step<'_>>, line: usize, color: u32) -> impl IntoElement {
    let problem = step.is_some_and(Step::problem);
    let pass = step.is_some_and(Step::passed);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let p = |x, y| bounds.origin + point(px(x), px(y));
            for y in [10., 34., 58.] {
                window.paint_quad(fill(
                    Bounds::new(p(0., y), size(px(56.), px(10.))),
                    rgb(INK),
                ));
            }
            let disc = |radius: f32, c| {
                fill(
                    Bounds::new(
                        p(56. - radius, 39. - radius),
                        size(px(2. * radius), px(2. * radius)),
                    ),
                    rgb(c),
                )
                .corner_radii(px(radius))
            };
            window.paint_quad(disc(39., STOCK));
            if problem || pass {
                route::verdict(window, p(56., 39.), 34., pass);
            } else {
                window.paint_quad(disc(34., color));
                route::mark(window, p(56., 39.), line, STOCK, 1.35);
            }
        },
    )
    .size_full()
}

// Show the neighboring observations, not a guessed exit status.
fn neighbors(w: &Worker, sample: Sample, data: &Snapshot, d: &Drill) -> String {
    let stops = route::steps(w, &d.id, data);
    // A live tool is displayed last, even when a newer event has arrived.
    // Avoid claiming an order inside the same sampled second.
    let mut before = None;
    let mut during = None;
    let mut after = None;
    for s in stops.into_iter().filter(|&s| !d.key.matches(s)) {
        if s.time() < sample.first {
            if before.is_none_or(|old: Step<'_>| s.time() > old.time()) {
                before = Some(s);
            }
        } else if s.time() <= sample.last {
            if matches!(s, Step::Record(_)) {
                during = Some(s);
            }
        } else if after.is_none_or(|old: Step<'_>| s.time() < old.time()) {
            after = Some(s);
        }
    }
    [("Before", before), ("During", during), ("Next", after)]
        .into_iter()
        .filter_map(|(when, step)| {
            step.map(|s| format!("{when}   /   {} · {}", s.caption(), stamp(s.time())))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Session metadata is stable across polls. These labels are presentation,
// never a task boundary or a reason to attribute someone else's activity.
pub(super) fn task_row(w: &Worker, id: &str, data: &Snapshot) -> String {
    if w.declared {
        return w.task.clone();
    }
    // A launch may be the only event with a work ID. It is not a progress stop.
    let records = data.events.iter().filter(|e| route::linked(w, id, e));
    let mut work = records.clone().map(|e| &e.work).filter(|id| !id.is_empty());
    if let Some(id) = work.next()
        && work.all(|other| other == id)
        && let Some(title) = data.titles.get(id)
    {
        return format!("Shared goal: {title}");
    }
    for e in records {
        if let Some(title) = data.subjects.get(e) {
            return format!("Linked change: {title}");
        }
    }
    "No task declared".into()
}

fn task_progress(steps: &[Step<'_>], data: &Snapshot) -> String {
    let mut latest = BTreeMap::new();
    let mut lines = Vec::new();
    for &step in steps.iter().rev() {
        if let Step::Record(e) = step
            && *latest.entry((&e.repo, &e.kind)).or_insert(e.at) == e.at
        {
            let change = data
                .subjects
                .get(e)
                .map(|s| format!(" · {s}"))
                .unwrap_or_default();
            lines.push(format!(
                "{}   /   {} · {}{change}",
                e.repo,
                step.caption(),
                stamp(step.time())
            ));
        }
    }
    if lines.is_empty() {
        if let Some(Step::Tool(t, live)) = steps.last() {
            return format!(
                "{} · {} · {}\nNo linked result yet.",
                if *live { "Running" } else { "Last seen" },
                t.tools.names(),
                stamp(t.last)
            );
        }
        return "No result linked to this task yet.".into();
    }
    lines.join("\n")
}

// One ticket, one observation. Keep timestamps and the source visible alongside the claim.
fn ticket_text(
    w: &Worker,
    focus: &Drill,
    step: Option<Step<'_>>,
    data: &Snapshot,
    now: i64,
    steps: &[Step<'_>],
) -> (String, String, String) {
    match &focus.key {
        Key::Start => (
            format!("SESSION   /   {}", stamp(w.started)),
            format!("{} opened in {}", w.agent, w.place),
            format!("{} · Session {}", w.state, focus.id),
        ),
        Key::Task => (
            if w.declared {
                "DECLARED TASK"
            } else {
                "SESSION CONTEXT"
            }
            .to_owned(),
            task_row(w, &focus.id, data),
            task_progress(steps, data),
        ),
        Key::Latest if w.no_repo_declared() && w.state=="Open" => (
            "WORKSPACE SESSION".into(),
            "No repo declared".into(),
            "In this session, name the task and repo with toimija intent \"Describe the task\" --scope repo-name.".into(),
        ),
        Key::Latest => (
            "SESSION ACTIVITY".into(),
            "No step reported".into(),
            format!(
                "{} opened {}. No tool or result linked to this task yet.",
                w.agent,
                stamp(w.started)
            ),
        ),
        _ if step.is_none() => (
            "NO LONGER VISIBLE".into(),
            "This step is no longer available.".into(),
            "Choose another stop or follow the latest activity.".into(),
        ),
        _ => {
            let s = step.unwrap();
            let (mut headline, _) = s.detail(data, now);
            let mut note = String::new();
            let source = match s {
                Step::Record(e) => {
                    if e.kind == "review.verdict" {
                        note = format!(
                            "Compared with {}.",
                            e.detail
                                .strip_prefix("Base ")
                                .map(crate::event::short)
                                .unwrap_or("an unknown base")
                        );
                    } else if e.kind != "check.finished" || e.status == "cached" {
                        note = e.explanation().into();
                    }
                    if let Some(newer) = later_result(e, data) {
                        let revision = if e.commit.is_empty() {
                            "same files"
                        } else {
                            "same commit"
                        };
                        note.push_str(&format!(
                            "\nLater on the {revision}: {} · {}",
                            Step::Record(newer).caption(),
                            stamp(newer.at.timestamp())
                        ));
                    }
                    let subject = data.subjects.get(e).filter(|_| e.kind != "session.traced");
                    if let Some(title) = subject {
                        note.push_str(&format!("\n{title}"));
                    }
                    format!(
                        "{}   /   {}   /   {}",
                        e.source.to_uppercase(),
                        e.repo,
                        e.summary()
                    )
                }
                Step::Tool(t, live) => {
                    let seen = if t.first == t.last {
                        format!("Seen once · {}", stamp(t.first))
                    } else {
                        format!("First {} · Last {}", stamp(t.first), stamp(t.last))
                    };
                    let action = match t.tools.action() {
                        "Cargo active" => "Cargo · subcommand unknown",
                        "Sykli active" => "Sykli · operation unknown",
                        action => action,
                    };
                    let status = if live { "LIVE" } else { "OBSERVED" };
                    note = neighbors(w, t, data, focus);
                    headline = action.into();
                    format!("{status}   /   {}\n{seen}", t.tools.names())
                }
                Step::Context(t) => {
                    headline = t.subject.clone();
                    format!(
                        "GIT   /   {}   /   {}",
                        t.repo,
                        crate::event::short(&t.commit)
                    )
                }
            };
            let source = if matches!(s, Step::Tool(..)) {
                source
            } else {
                format!("{source}\n{}", stamp(s.time()))
            };
            (source, headline, note.trim().to_owned())
        }
    }
}

fn ticket(
    w: &Worker,
    board: &Board,
    focus: &Drill,
    step: Option<Step<'_>>,
    text: (String, String, String),
    cx: &mut Context<Leon>,
) -> Div {
    let (source, headline, note) = text;
    let mut body = col()
        .flex_1()
        .min_w_0()
        .gap_3()
        .child(
            row()
                .gap_4()
                .child(div().w(px(96.)).h(px(78.)).flex_none().child(signal(
                    step,
                    w.line_no,
                    route::color(w),
                )))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label(source, MUTED))
                        .child(
                            div()
                                .text_size(px(26.))
                                .line_height(px(30.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(headline),
                        ),
                ),
        )
        .when(!note.is_empty(), |b| {
            b.child(div().text_size(px(16.)).line_height(px(22.)).child(note))
        });
    if let Some(Step::Record(e)) = step
        && board.extra.repos.contains(&e.repo)
    {
        body = body.child(label("LIVE ONLY   /   Not saved to history", MUTED));
    } else if let Some(Step::Record(_)) = step {
        let target = focus.clone();
        body = body.child(row().child(button(
            "event-link",
            "OPEN RECORD  →",
            false,
            cx,
            move |v| v.open_record(&target),
        )));
    }
    if focus.key == Key::Start && !w.scope.is_empty() {
        let places = w.scope.join("   ·   ");
        body = body.child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(rgb(RULE))
                .child(label("DECLARED SCOPE", MUTED))
                .child(div().mt_1().text_size(px(14.)).child(places)),
        );
    }
    body
}

pub(super) fn page(
    d: &Drill,
    board: &Board,
    data: &Snapshot,
    checks: &mut Checks,
    paths: &[(String, PathBuf)],
    cx: &mut Context<Leon>,
) -> Div {
    let mut body = col().mx_8().flex_1().min_h_0();
    let Some(w) = d.worker(board) else {
        let text = if board.rows.contains_key(&d.id) {
            "The task changed. Return to the board to see the new route."
        } else {
            "Session no longer visible. It may have ended or its report is unavailable."
        };
        return body.child(title(text)).child(row().child(button(
            "back-to-board",
            "←  ALL AGENTS",
            false,
            cx,
            |v| v.drill = None,
        )));
    };
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp();
    let steps = route::steps(w, &d.id, data);
    let (focus, picked) = d.resolve(&steps);
    let color = route::color(w);
    body = body.child(route::headings().mx_0()).child(route::lane(
        w,
        &d.id,
        data,
        now,
        cx,
        Some(&focus.key),
    ));
    for diagnostic in diagnostic_lines(
        board,
        !data.incomplete.is_empty(),
        "Partial coverage · see All agents for missing sources",
    ) {
        body = body.child(label(diagnostic, RUST));
    }
    let top = row()
        .flex_none()
        .h(px(38.))
        .justify_between()
        .child(label("STOPS   /   UTC ↓", MUTED))
        .child(button(
            "latest",
            "FOLLOW LATEST",
            d.key == Key::Latest,
            cx,
            |v| {
                if let Some(d) = &mut v.drill {
                    d.key = Key::Latest;
                    d.scroll.scroll_to_item(0);
                }
            },
        ));
    let mut list = col()
        .id("route-log")
        .min_h_0()
        .flex_1()
        .overflow_y_scroll()
        .track_scroll(&d.scroll);
    let stops = steps
        .iter()
        .rev()
        .map(|&s| {
            let time = chrono::DateTime::from_timestamp(s.time(), 0)
                .map(|t| t.format("%H:%M:%S").to_string())
                .unwrap_or_else(|| "—".into());
            let status = match s {
                Step::Record(e) => format!("{time}  /  {}", e.repo),
                Step::Tool(t, _) => format!("{time}  /  {}", t.tools.names()),
                Step::Context(t) => format!("{time}  /  {}", t.repo),
            };
            (Key::of(s), s.caption(), status, Some(s))
        })
        .chain([
            (
                Key::Task,
                if w.declared { "Task" } else { "Context" },
                task_row(w, &d.id, data),
                None,
            ),
            (Key::Start, "Opened", stamp(w.started), None),
        ]);
    for (i, (key, name, detail, step)) in stops.enumerate() {
        let problem = step.is_some_and(Step::problem);
        let pass = step.is_some_and(Step::passed);
        let start = key == Key::Start;
        let number = w.line_no;
        let active = focus.key == key;
        let target = Drill { key, ..d.clone() };
        let fg = if active {
            STOCK
        } else if problem {
            RUST
        } else {
            INK
        };
        list = list.child(
            row()
                .id(("stop", i))
                .cursor_pointer()
                .flex_none()
                .h(px(60.))
                .gap_3()
                .bg(rgb(if active { INK } else { STOCK }))
                .when(!active, |s| s.hover(|s| s.bg(rgb(0xe9e3d3))))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.drill = Some(target.clone());
                    cx.notify();
                }))
                .child(
                    col()
                        .ml_4()
                        .w(px(28.))
                        .h_full()
                        .items_center()
                        .child(div().w(px(5.)).flex_1().bg(rgb(color)))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    let center = bounds.center();
                                    if problem || pass {
                                        route::verdict(window, center, 12., pass);
                                    } else if start {
                                        route::mark(
                                            window,
                                            center,
                                            number,
                                            if active { STOCK } else { color },
                                            1.,
                                        );
                                    } else {
                                        let dot = |r: f32, c| {
                                            fill(
                                                Bounds::new(
                                                    center - point(px(r), px(r)),
                                                    size(px(r * 2.), px(r * 2.)),
                                                ),
                                                rgb(c),
                                            )
                                            .corner_radii(px(r))
                                        };
                                        window.paint_quad(dot(
                                            10.,
                                            if active { STOCK } else { color },
                                        ));
                                        window.paint_quad(dot(
                                            6.,
                                            if active { color } else { STOCK },
                                        ));
                                    }
                                },
                            )
                            .size(px(24.))
                            .flex_none(),
                        )
                        .child(div().w(px(5.)).flex_1().when(!start, |s| s.bg(rgb(color)))),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(title(name).text_color(rgb(fg)))
                        .child(label(detail, if active { STOCK } else { MUTED }).truncate()),
                ),
        );
    }
    let panel = col()
        .w(relative(0.35))
        .h_full()
        .pr_4()
        .child(top)
        .child(list);
    let info = col()
        .flex_1()
        .min_w_0()
        .h_full()
        .border_l_1()
        .border_color(rgb(INK))
        .child(div().h(px(8.)).flex_none().bg(rgb(color)))
        .child(
            col()
                .id(SharedString::from(format!(
                    "ticket-{}-{}-{}",
                    focus.id,
                    focus.since,
                    match picked {
                        Some(Step::Tool(t, _)) => t.first,
                        Some(s) => s.time(),
                        None if focus.key == Key::Start => -1,
                        None => 0,
                    }
                )))
                .overflow_y_scroll()
                .min_h_0()
                .flex_1()
                .p_5()
                .child(
                    ticket(
                        w,
                        board,
                        &focus,
                        picked,
                        ticket_text(w, &focus, picked, data, now, &steps),
                        cx,
                    )
                    .flex_none(),
                )
                .children(checks.panel(w, picked, data, paths, cx))
                .children(git::panel(w, cx)),
        );
    body.child(
        row()
            .flex_1()
            .min_h_0()
            .items_start()
            .child(panel)
            .child(info),
    )
}
#[cfg(test)]
mod tests {
    use super::{Board, Drill, Event, Key, Snapshot, Step, Tab, later_result};
    use serde_json::json;
    fn record(t: i64, status: &str) -> Event {
        Event {
            repo: "demo".into(),
            operation: "a".into(),
            kind: "check.finished".into(),
            id: format!("event-{t}"),
            at: chrono::DateTime::from_timestamp(t, 0).unwrap(),
            status: status.into(),
            commit: "one".into(),
            tree: "same".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_live_tool_is_drawn_last_but_neighbors_follow_sample_times() {
        let mut b = session();
        let worker = b.rows.get_mut("a").unwrap();
        let sample = super::Sample {
            id: 0,
            first: 120,
            last: 125,
            tools: super::Tools(super::TOOLS.map(|t| t.0 == "cargo")),
        };
        worker.running = Some(sample.tools);
        worker.samples.push(sample);
        let data = Snapshot {
            events: vec![
                record(130, "passed"),
                record(125, "partial"),
                record(115, "failed"),
            ],
            ..Default::default()
        };
        let d = Drill::new("a", worker, Key::of(Step::Tool(sample, true)));
        let text = super::neighbors(worker, sample, &data, &d);
        assert!(text.contains("Next   /   Checks passed"), "{text}");
        assert!(text.contains("Before   /   Checks failed"));
        assert!(text.contains("During   /   Checks partial"));
        assert!(!text.contains("No later result"));
    }

    #[test]
    fn only_a_later_unambiguous_result_for_the_same_session_and_revision() {
        let old = record(110, "failed");
        let later = record(120, "passed");
        let mut data = Snapshot {
            events: vec![
                Event {
                    repo: "other".into(),
                    ..record(160, "passed")
                },
                Event {
                    kind: "review.verdict".into(),
                    ..record(150, "fine")
                },
                Event {
                    operation: "b".into(),
                    ..record(140, "passed")
                },
                Event {
                    commit: "two".into(),
                    ..record(130, "passed")
                },
                later.clone(),
                old.clone(),
            ],
            ..Default::default()
        };
        assert_eq!(later_result(&old, &data), Some(&later));
        assert_eq!(later_result(&later, &data), None);
        data.events.insert(5, record(120, "blocked"));
        assert_eq!(later_result(&old, &data), None);
    }

    #[test]
    fn a_review_on_a_different_base_is_not_a_retry() {
        let review = |time, status, base: &str| Event {
            kind: "review.verdict".into(),
            detail: format!("Base {base}"),
            ..record(time, status)
        };
        let blocked = review(110, "blocking", "first");
        let mut data = Snapshot {
            events: vec![review(130, "fine", "second")],
            ..Default::default()
        };
        assert_eq!(later_result(&blocked, &data), None);
        let retry = review(120, "look", "first");
        data.events.push(retry.clone());
        assert_eq!(later_result(&blocked, &data), Some(&retry));
    }

    fn session() -> Board {
        let mut board = Board::default();
        board.ingest("demo",&json!({"coverage":{"status":"available"},"sessions":[
            {"id":"a","started_at":100,"agent":["codex"],"intent":"Fix tests","pid_check":"alive","liveness":"active"},
            {"id":"b","started_at":90,"agent":["codex"],"intent":"Other work","pid_check":"alive","liveness":"active"}]}),false);
        board
    }

    fn cargo_tools() -> super::Tools {
        super::Tools(super::TOOLS.map(|tool| tool.0 == "cargo"))
    }

    fn busy_process() -> super::ProcessSample {
        super::ProcessSample::parse("10 1 toimija\n11 10 codex\n12 11 cargo\n")
    }

    fn observe_busy(board: &mut Board, sample: &super::ProcessSample, at: i64) {
        let previous = board.clone();
        super::observe_process_sample(board, Some(&previous), sample, at);
    }

    fn observe_running(board: &mut Board, running: Option<super::Tools>, at: i64) {
        let previous = board.clone();
        board.rows.get_mut("a").unwrap().running = running;
        board.observe(Some(&previous), at);
    }

    #[test]
    fn workspace_with_no_task_or_scope_explains_the_gap() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        let mut b = Board::default();
        b.ingest("Workspace",&json!({"coverage":{"status":"available"},"sessions":[
            {"id":"no-scope","started_at":100,"agent":["vibe"],"worktree":"/work","pid_check":"alive","liveness":"active"}]}),false);
        v.board = Some(b);
        assert!(v.copy_text().unwrap().contains("No repo declared"));
        v.route_key("enter");
        assert!(v.copy_text().unwrap().contains("--scope"));
    }

    #[test]
    fn copied_task_and_stop_stay_with_the_selected_session() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        let mut board = session();
        let w = board.rows.get_mut("a").unwrap();
        w.declared = false;
        w.task = "reviewer".into();
        w.place = "worktree".into();
        let mut failed = record(110, "failed");
        failed.work = "work".into();
        failed.run = "run-110".into();
        v.data.titles.insert("work".into(), "Repair login".into());
        v.data.events = vec![failed.clone()];
        v.board = Some(board);
        let all = v.copy_text().unwrap();
        assert!(all.contains("Shared goal: Repair login") && all.contains("Other work"));
        assert!(!all.contains("worktree"));
        assert!(all.contains("Session: reviewer"));
        v.route_key("enter");
        v.route_key("down");
        let task = v.copy_text().unwrap();
        assert!(task.contains("Repair login") && !task.contains("Other work"));
        v.route_key("up");
        v.data.events.insert(0, record(120, "passed"));
        assert!(v.copy_text().unwrap().contains("run-110"));
        v.data.events.pop();
        assert!(v.copy_text().is_none());
    }

    #[test]
    fn launch_work_id_supplies_context_but_never_a_result() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        let mut b = session();
        b.rows.get_mut("a").unwrap().declared = false;
        v.board = Some(b);
        v.data.titles.insert("launch".into(), "Repair login".into());
        v.data.events = vec![Event {
            kind: "work.started".into(),
            work: "launch".into(),
            ..record(100, "started")
        }];
        let board = v.copy_text().unwrap();
        assert!(board.contains("Shared goal: Repair login") && board.contains("No step reported"));
        v.board
            .as_mut()
            .unwrap()
            .rows
            .get_mut("a")
            .unwrap()
            .task_since = 105;
        assert!(!v.copy_text().unwrap().contains("Repair login"));
    }

    #[test]
    fn tied_results_do_not_mask_a_failure() {
        let events = [
            record(109, "cached"),
            record(110, "failed"),
            record(110, "passed"),
        ];
        let progress =
            super::task_progress(&events.each_ref().map(Step::Record), &Snapshot::default());
        assert!(progress.contains("Checks failed") && progress.contains("Checks passed"));
        assert!(!progress.contains("Checks reused"));
    }

    #[test]
    fn copying_the_board_or_agent_keeps_the_git_coverage_warning() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        let mut b = session();
        b.rows.get_mut("a").unwrap().git_partial = true;
        v.board = Some(b);
        assert!(v.copy_text().unwrap().contains("Partial Git status"));
        v.route_key("enter");
        assert!(v.copy_text().unwrap().contains("Partial Git status"));
        v.route_key("right");
        assert!(!v.copy_text().unwrap().contains("Partial Git status"));
    }

    #[test]
    fn process_only_diagnostics_are_verbatim_not_partial_coverage() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        let mut board = session();
        let error = "Running tools unavailable: ps failed".to_owned();
        board.fail_process(error.clone());
        let stale = "Current tool activity unknown; previous samples are stale.".to_owned();
        assert_eq!(
            super::diagnostic_lines(
                &board,
                false,
                "Partial coverage · see All agents for missing sources"
            ),
            vec![error.clone(), stale.clone()]
        );
        v.board = Some(board);

        let all = v.copy_text().unwrap();
        assert!(v.route_key("enter"));
        let detail = v.copy_text().unwrap();
        for text in [&all, &detail] {
            assert!(text.contains(&error), "{text}");
            assert!(text.contains(&stale), "{text}");
            assert!(!text.contains("Partial coverage"), "{text}");
            assert!(!text.contains("missing sources"), "{text}");
        }
    }

    #[test]
    fn scan_and_process_diagnostics_keep_distinct_labels() {
        let mut board = session();
        board.gaps.insert("demo: scan gap".into());
        let error = "Running tools unavailable: ps failed".to_owned();
        board.fail_process(error.clone());
        let scan = "Partial coverage · see All agents for missing sources".to_owned();
        let stale = "Current tool activity unknown; previous samples are stale.".to_owned();
        assert_eq!(
            super::diagnostic_lines(&board, false, &scan),
            vec![scan, error, stale]
        );
    }

    #[test]
    fn task_stops_distinguish_agents_sharing_the_same_worktree() {
        let b = session();
        let data = Snapshot::default();
        assert_eq!(b.rows["a"].place, b.rows["b"].place);
        assert_eq!(super::task_row(&b.rows["a"], "a", &data), "Fix tests");
        assert_eq!(super::task_row(&b.rows["b"], "b", &data), "Other work");
    }

    #[test]
    fn a_pinned_stop_survives_reordering_and_opens_the_exact_record() {
        let mut v = crate::ui::tests::view();
        v.switch(Tab::Live);
        v.board = Some(session());
        let failed = record(110, "failed");
        v.data.events = vec![record(120, "passed"), failed.clone()];
        assert!(v.route_key("enter"));
        assert!(v.route_key("down"));
        let selected = v.drill.clone().unwrap();
        assert!(selected.key.matches(Step::Record(&failed)));
        let mut fresh = v.data.clone();
        fresh.events.insert(
            0,
            Event {
                repo: "other".into(),
                ..failed.clone()
            },
        );
        fresh.events.insert(0, record(130, "cached"));
        v.refresh(fresh);
        v.open_record(&selected);
        assert!(v.tab == Tab::All);
        assert_eq!(v.data.events[v.selected.unwrap()], failed);
        v.switch(Tab::Live);
        assert!(v.route_key("right"));
        assert_eq!(v.drill.as_ref().unwrap().id, "b");
        assert!(v.route_key("escape"));
        assert!(v.drill.is_none());
    }

    #[test]
    fn no_step_selects_task_first_and_same_second_changes_do_not_retarget() {
        let mut v = crate::ui::tests::view();
        v.data = Snapshot::default();
        v.board = Some(session());
        v.route_key("enter");
        v.route_key("down");
        let d = v.drill.as_ref().unwrap();
        assert!(d.key == Key::Task);
        let mut b = session();
        b.rows.get_mut("a").unwrap().task = "Different task".into();
        assert!(d.worker(&b).is_none());
    }

    #[test]
    fn latest_drill_uses_identity_after_same_timestamp_fail_and_recovery() {
        let mut board = session();
        board.rows.get_mut("a").unwrap().pid = Some(10);
        let busy = busy_process();
        observe_busy(&mut board, &busy, 100);
        let first = board.rows["a"].samples[0];

        board.fail_process("ps failed".into());
        observe_busy(&mut board, &busy, 100);

        let samples = &board.rows["a"].samples;
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].id, first.id);
        assert_eq!((samples[0].first, samples[0].tools), (100, first.tools));
        assert_eq!((samples[1].first, samples[1].tools), (100, first.tools));
        assert_ne!(samples[0].id, samples[1].id);
        let second = samples[1];
        let data = Snapshot::default();
        let steps = super::route::steps(&board.rows["a"], "a", &data);

        let latest = Drill::new("a", &board.rows["a"], Key::Latest);
        let (focus, picked) = latest.resolve(&steps);
        assert!(matches!(focus.key, Key::Tool(id, _, _) if id == second.id));
        assert!(matches!(picked, Some(Step::Tool(sample, true)) if sample.id == second.id));

        let old = Drill::new("a", &board.rows["a"], Key::of(Step::Tool(first, false)));
        let (_, picked) = old.resolve(&steps);
        assert!(matches!(picked, Some(Step::Tool(sample, false)) if sample.id == first.id));
    }

    #[test]
    fn repeated_clamped_samples_keep_distinct_drill_identities() {
        use std::collections::BTreeSet;

        let mut board = session();
        let tools = cargo_tools();
        observe_running(&mut board, Some(tools), 110);
        observe_running(&mut board, None, 110);
        observe_running(&mut board, Some(tools), 105);
        observe_running(&mut board, None, 105);
        observe_running(&mut board, Some(tools), 104);
        observe_running(&mut board, None, 103);

        let samples = &board.rows["a"].samples;
        assert_eq!(samples.len(), 3);
        assert!(
            samples
                .iter()
                .all(|sample| sample.first == 110 && sample.tools == tools)
        );
        assert_eq!(
            samples
                .iter()
                .map(|sample| sample.id)
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        assert_eq!(board.rows["a"].sample_floor, 110);
        let newest = samples[2];
        let middle = samples[1];
        let data = Snapshot::default();
        let steps = super::route::steps(&board.rows["a"], "a", &data);

        let latest = Drill::new("a", &board.rows["a"], Key::Latest);
        let (focus, picked) = latest.resolve(&steps);
        assert!(matches!(focus.key, Key::Tool(id, _, _) if id == newest.id));
        assert!(matches!(picked, Some(Step::Tool(sample, false)) if sample.id == newest.id));

        let pinned = Drill::new("a", &board.rows["a"], Key::of(Step::Tool(middle, false)));
        let (_, picked) = pinned.resolve(&steps);
        assert!(matches!(picked, Some(Step::Tool(sample, false)) if sample.id == middle.id));
    }

    #[test]
    fn ended_or_retasked_sessions_do_not_retarget_the_stop() {
        let mut b = session();
        let d = Drill::new("a", &b.rows["a"], Key::Latest);
        b.rows.get_mut("a").unwrap().declared = false;
        assert!(d.worker(&b).is_none());
        b.rows.get_mut("a").unwrap().declared = true;
        b.rows.get_mut("a").unwrap().task_since = 130;
        assert!(d.worker(&b).is_none());
        b.rows.remove("a");
        assert!(d.worker(&b).is_none());
    }
}
