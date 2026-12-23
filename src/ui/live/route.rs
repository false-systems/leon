//! A session is the line. Stops are observations, not a required pipeline.
use super::*;

pub(super) const LIMIT: usize = 4;
const BLUE: u32 = 0x204c96;
pub(super) const RED: u32 = 0xbf4125;
const GOLD: u32 = OCHRE;
pub(super) const TEAL: u32 = 0x206456;
pub(super) const STOCK: u32 = PAPER;
const AGENT: f32 = 0.21;
const TASK: f32 = 0.46;

#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    Record(&'a Event),
    Tool(Sample, bool),
    Context(&'a Tip),
}
impl Step<'_> {
    pub(super) fn time(self) -> i64 {
        match self {
            Self::Record(e) => e.at.timestamp(),
            Self::Tool(sample, _) => sample.last,
            Self::Context(t) => t.at,
        }
    }
    pub(super) fn caption(self) -> &'static str {
        match self {
            Self::Record(e) => match e.status.as_str() {
                "fine" => "Review clean",
                "blocking" => "Review blocked",
                "look" => "Review flagged",
                "passed" => "Checks passed",
                "cached" => "Checks reused",
                "failed" => "Checks failed",
                "partial" => "Checks partial",
                "errored" => "Check error",
                "blocked" => "Check blocked",
                "traced" => "Commit link",
                _ => e.name(),
            },
            Self::Tool(sample, false) => match sample.tools.action() {
                "Linting Rust" => "Rust lint",
                "Formatting Rust" => "Rust format",
                "Compiling Rust" => "Rust compile",
                "Cargo active" => "Cargo seen",
                "Sykli active" => "Sykli seen",
                other => other,
            },
            Self::Tool(sample, true) => sample.tools.action(),
            Self::Context(..) => "Checkout tip",
        }
    }
    pub(super) fn passed(self) -> bool {
        matches!(self, Self::Record(e) if matches!(e.status.as_str(), "passed" | "fine"))
    }
    pub(super) fn problem(self) -> bool {
        matches!(self,Self::Record(e) if e.problem())
    }
    pub(super) fn detail(self, data: &Snapshot, now: i64) -> (String, String) {
        let age = ago(now.saturating_sub(self.time()));
        match self {
            Self::Record(e) => {
                let text = if e.kind == "session.traced" {
                    data.subjects.get(e).map_or_else(
                        || "Linked to a commit".into(),
                        |s| format!("Linked commit: {s}"),
                    )
                } else {
                    e.headline()
                };
                (text, format!("{}  /  {age}", e.repo))
            }
            Self::Tool(sample, live) => {
                let action = sample.tools.action();
                let tools = sample.tools.names();
                if live {
                    (action.into(), format!("Now  /  {tools}"))
                } else {
                    (
                        self.caption().into(),
                        format!("Last seen {age}  /  {tools}"),
                    )
                }
            }
            Self::Context(t) => (
                format!("In scope: {}", t.subject),
                format!("{} commit  /  {age}", t.repo),
            ),
        }
    }
}

pub(super) fn linked(w: &Worker, id: &str, e: &Event) -> bool {
    e.operation == id && e.at.timestamp() >= w.task_since
}

pub(super) fn steps<'a>(w: &'a Worker, id: &str, data: &'a Snapshot) -> Vec<Step<'a>> {
    // Store order is newest first. At equal resolution prefer a recorded
    // outcome to an old sample. Never infer individual activity from a shared ID.
    let mut stops: Vec<_> = w
        .samples
        .iter()
        .enumerate()
        .map(|(i, &sample)| Step::Tool(sample, i + 1 == w.samples.len() && w.running.is_some()))
        .collect();
    let events: Vec<_> = data
        .events
        .iter()
        .filter(|e| linked(w, id, e) && e.kind != "work.started")
        .map(Step::Record)
        .collect();
    if events.is_empty()
        && let Some(tip) = &w.nearby
        && tip.at >= w.task_since
        && w.running.is_none()
        && w.samples.last().is_none_or(|s| s.last <= tip.at)
    {
        stops.push(Step::Context(tip));
    }
    stops.extend(events.into_iter().rev());
    stops.sort_by_key(|s| (matches!(s, Step::Tool(_, true)), s.time()));
    stops
}

// A perspective railway cut from flat ink, with three bands across the horizon.
fn poster() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let at = |x: f32, y: f32| bounds.origin + point(px(x * width), px(y * height));
            // The landscape scales with the window; the sun stays circular.
            let r = height * 0.49;
            let sun = at(0.74, 0.50);
            window.paint_quad(
                fill(
                    Bounds::new(sun - point(px(r), px(r)), size(px(r * 2.), px(r * 2.))),
                    rgb(RED),
                )
                .corner_radii(px(r)),
            );
            let mut polygon = |pts: &[(f32, f32)], color: u32| {
                let mut shape = PathBuilder::fill();
                shape.move_to(at(pts[0].0, pts[0].1));
                for &(x, y) in &pts[1..] {
                    shape.line_to(at(x, y));
                }
                shape.close();
                if let Ok(p) = shape.build() {
                    window.paint_path(p, rgb(color));
                }
            };
            // Horizontal sky cuts and a folded ridge behind the express.
            for i in 0..3 {
                let y = 0.25 + i as f32 * 0.06;
                let x = 0.71 - i as f32 * 0.025;
                polygon(&[(x, y), (1., y), (1., y + 0.016), (x, y + 0.016)], STOCK);
                polygon(
                    &[(0.83, y), (1., y), (1., y + 0.016), (0.83, y + 0.016)],
                    INK,
                );
            }
            polygon(&[(0., 0.64), (0.22, 0.06), (0.44, 0.64)], BLUE);
            polygon(&[(0.22, 0.06), (0.44, 0.64), (0.29, 0.64)], 0x10327c);
            polygon(&[(0.29, 0.64), (0.46, 0.20), (0.63, 0.64)], GOLD);
            polygon(&[(0.46, 0.20), (0.63, 0.64), (0.53, 0.64)], OXIDE);
            polygon(&[(0., 0.64), (1., 0.64), (1., 1.), (0., 1.)], STOCK);
            // Angular nose, windscreen and a row of windows above the rails.
            polygon(&[(0.54, 0.64), (0.62, 0.46), (1., 0.46), (1., 0.64)], INK);
            polygon(
                &[(0.60, 0.55), (0.625, 0.49), (0.665, 0.49), (0.65, 0.55)],
                STOCK,
            );
            for i in 0..12 {
                let x = 0.68 + i as f32 * 0.026;
                polygon(
                    &[(x, 0.50), (x + 0.017, 0.50), (x + 0.017, 0.55), (x, 0.55)],
                    STOCK,
                );
            }
            polygon(&[(0.57, 0.59), (1., 0.59), (1., 0.615), (0.56, 0.615)], RED);
            for y in [0.66, 0.75, 0.84] {
                polygon(&[(0., y), (1., y), (1., y + 0.035), (0., y + 0.035)], INK);
            }
            polygon(&[(0., 1.), (0.53, 0.65), (0.62, 0.65), (0.54, 1.)], STOCK);
            for (x, color) in [(0., INK), (0.17, RED), (0.34, INK)] {
                let end = 0.53 + x * 0.17;
                polygon(
                    &[(x, 1.), (end, 0.65), (end + 0.022, 0.65), (x + 0.14, 1.)],
                    color,
                );
            }
        },
    )
    .size_full()
}

pub(super) fn header(
    cx: &mut Context<Leon>,
    open: bool,
    feedback: Option<(Instant, &'static str)>,
) -> Div {
    row()
        .mx_8()
        .h(px(136.))
        .flex_none()
        .gap_6()
        .child(
            col()
                .flex_none()
                .child(
                    div()
                        .font_family("Futura")
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(40.))
                        .line_height(px(56.))
                        .child(APP_NAME),
                )
                .child(
                    row()
                        .justify_between()
                        .child(label("NOW  /  THIS MAC", MUTED))
                        .child(copy_button(
                            if open {
                                "COPY DETAILS ⌘C"
                            } else {
                                "COPY BOARD ⌘C"
                            },
                            feedback,
                            cx,
                        ))
                        .child(button(
                            "history",
                            if open {
                                "←  ALL AGENTS"
                            } else {
                                "HISTORY  →"
                            },
                            false,
                            cx,
                            move |v| {
                                if open {
                                    v.drill = None;
                                } else {
                                    v.switch(Tab::Briefing)
                                }
                            },
                        )),
                ),
        )
        .child(div().flex_1().h(px(128.)).child(poster()))
}

// The same cut-out marks the agent and the departure point, even in grayscale.
pub(super) fn mark(
    window: &mut Window,
    center: Point<Pixels>,
    line: usize,
    color: u32,
    scale: f32,
) {
    let p = |x: f32, y: f32| center + point(px(x * scale), px(y * scale));
    let mut shape = PathBuilder::fill();
    let points = match line % 4 {
        0 => &[(-10., -10.), (10., -10.), (10., 10.), (-10., 10.)][..],
        1 => {
            window.paint_quad(
                fill(
                    Bounds::new(p(-11., -11.), size(px(22. * scale), px(22. * scale))),
                    rgb(color),
                )
                .corner_radii(px(11. * scale)),
            );
            return;
        }
        2 => &[(0., -12.), (12., 10.), (-12., 10.)],
        _ => &[(0., -12.), (12., 0.), (0., 12.), (-12., 0.)],
    };
    shape.move_to(p(points[0].0, points[0].1));
    for &(x, y) in &points[1..] {
        shape.line_to(p(x, y));
    }
    shape.close();
    if let Ok(path) = shape.build() {
        window.paint_path(path, rgb(color));
    }
}

// A session keeps its line while the board reorders. Repeat the departure
// stencil on its plate; the number distinguishes lines after shapes repeat.
fn plate(w: &Worker, who: String, compact: bool) -> Div {
    let n = w.line_no;
    let ink = color(w);
    let (font, font_size, leading) = match w.agent.chars().count() {
        0..=6 => ("Futura", 23., 30.),
        7..=10 => ("Futura", 19., 26.),
        _ => ("Geist Mono", 14., 20.),
    };
    let print = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let block = |x, y, w, h, c| fill(Bounds::new(at(x, y), size(px(w), px(h))), rgb(c));
            window.paint_quad(block(0., 0., 72., 72., ink));
            // Three rails meet the large cut-out on the worker module.
            for y in [22., 33., 44.] {
                window.paint_quad(block(0., y, 38., 6., INK));
            }
            mark(window, at(42., 36.), n, STOCK, 2.1);
            mark(window, at(42., 36.), n, INK, 0.93);
            window.paint_quad(block(0., 0., 12., 12., GOLD));
        },
    )
    .size(px(72.))
    .flex_none();
    row()
        .w(relative(AGENT))
        .flex_none()
        .bg(rgb(INK))
        .gap_3()
        .pr_2()
        .child(print)
        .child(
            col()
                .flex_1()
                .min_w_0()
                .child(
                    row()
                        .gap_2()
                        .child(
                            label(format!("{:02}", n + 1), GOLD)
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(13.)),
                        )
                        .child(div().h(px(1.)).bg(rgb(PATINA)).flex_1()),
                )
                .child(
                    div()
                        .font_family(font)
                        .text_size(px(font_size))
                        .line_height(px(leading))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(STOCK))
                        .when(compact, |s| s.line_clamp(2))
                        .child(w.agent.clone()),
                )
                .child(label(who, STOCK)),
        )
}

// The same verdict at three scales: route, stop list and open ticket.
pub(super) fn verdict(window: &mut Window, center: Point<Pixels>, r: f32, pass: bool) {
    window.paint_quad(
        fill(
            Bounds::new(center - point(px(r), px(r)), size(px(r * 2.), px(r * 2.))),
            rgb(if pass { TEAL } else { RED }),
        )
        .corner_radii(px(r)),
    );
    let mut glyph = PathBuilder::stroke(px(r * 0.23));
    let p = |x: f32, y: f32| center + point(px(r * x), px(r * y));
    if pass {
        glyph.move_to(p(-0.5, 0.));
        glyph.line_to(p(-0.09, 0.4));
        glyph.line_to(p(0.52, -0.43));
    } else {
        for dy in [0.4, -0.4] {
            glyph.move_to(p(-0.4, -dy));
            glyph.line_to(p(0.4, dy));
        }
    }
    if let Ok(path) = glyph.build() {
        window.paint_path(path, rgb(STOCK));
    }
}

fn track(
    w: &Worker,
    steps: &[Step<'_>],
    color: u32,
    id: &str,
    cx: &mut Context<Leon>,
    selected: Option<&detail::Key>,
) -> Div {
    // Anchor start, task and latest at the same positions on every line.
    let omitted = steps.len() > LIMIT;
    let recent = &steps[steps.len().saturating_sub(LIMIT)..];
    let mut stops = vec![
        (0.07, "Start", true, false),
        (
            0.25,
            if w.declared {
                "Task set"
            } else {
                "Task unknown"
            },
            w.declared,
            false,
        ),
    ];
    for (i, s) in recent.iter().enumerate() {
        let x = 0.90 - (recent.len() - i - 1) as f32 * 0.16;
        stops.push((x, s.caption(), !matches!(s, Step::Context(..)), s.problem()));
    }
    if recent.is_empty() {
        stops.push((0.90, "No step yet", false, false));
    }
    let last_index = stops.len() - 1;
    let passed: Vec<_> = recent.iter().map(|s| s.passed()).collect();
    let marks = stops.clone();
    let number = w.line_no;
    let line = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let at = |x: f32| bounds.origin + point(px(width * x), px(17.));
            for (i, pair) in marks.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let dashed = !a.2 || !b.2 || (i == 1 && omitted);
                let mut path = PathBuilder::stroke(px(if dashed { 3. } else { 9. }));
                if dashed {
                    path = path.dash_array(&[px(11.), px(7.)]);
                }
                path.move_to(at(a.0));
                path.line_to(at(b.0));
                if let Ok(p) = path.build() {
                    window.paint_path(p, rgb(if dashed { MUTED } else { color }));
                }
                if !dashed {
                    let center = at((a.0 + b.0) * 0.5);
                    let mut chevron = PathBuilder::stroke(px(2.5));
                    chevron.move_to(center - point(px(3.), px(5.)));
                    chevron.line_to(center + point(px(2.), px(0.)));
                    chevron.line_to(center + point(px(-3.), px(5.)));
                    if let Ok(path) = chevron.build() {
                        window.paint_path(path, rgb(STOCK));
                    }
                }
            }
            for (i, &(x, _, known, problem)) in marks.iter().enumerate() {
                let center = at(x);
                if i == 0 {
                    mark(window, center, number, color, 1.);
                    continue;
                }
                let last = i + 1 == marks.len();
                let c = if !known { MUTED } else { color };
                let mut disc = |radius: f32, ink| {
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                center - point(px(radius), px(radius)),
                                size(px(radius * 2.), px(radius * 2.)),
                            ),
                            rgb(ink),
                        )
                        .corner_radii(px(radius)),
                    )
                };
                let pass = i >= 2 && passed.get(i - 2) == Some(&true);
                let r = if last && known {
                    14.
                } else if problem || pass {
                    12.
                } else {
                    9.
                };
                disc(r + 2., STOCK);
                if problem || pass {
                    verdict(window, center, r, pass);
                } else {
                    disc(r, c);
                    disc(r - 4., STOCK);
                    if known && last {
                        disc(6., c);
                    }
                }
            }
        },
    )
    .absolute()
    .size_full();
    let mut rail = div().relative().h(px(58.)).flex_none().child(line);
    for (index, (x, word, known, problem)) in stops.into_iter().enumerate() {
        let key = match index {
            0 => detail::Key::Start,
            1 => detail::Key::Task,
            i => recent
                .get(i - 2)
                .map_or(detail::Key::Latest, |s| detail::Key::of(*s)),
        };
        let active = selected == Some(&key);
        let latest = index == last_index && known;
        let drill = Drill::new(id, w, key);
        let text = if omitted && x == 0.25 {
            format!("{word} …")
        } else {
            word.into()
        };
        rail = rail.child(
            div()
                .absolute()
                .left(relative(x - 0.07))
                .w(relative(0.14))
                .top_0()
                .h_full()
                .pt(px(34.))
                .id((SharedString::from(id.to_string()), index))
                .cursor_pointer()
                .hover(|s| s.border_b_2().border_color(rgb(color)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.drill = Some(drill.clone());
                    cx.notify();
                }))
                .text_center()
                .child(
                    label(
                        text,
                        if active || (latest && selected.is_none()) {
                            STOCK
                        } else if problem {
                            RUST
                        } else if known {
                            INK
                        } else {
                            MUTED
                        },
                    )
                    .text_size(px(13.))
                    .line_height(px(21.))
                    .when(active, |s| s.bg(rgb(INK)))
                    .when(latest && selected.is_none(), |s| {
                        s.bg(rgb(if problem {
                            RUST
                        } else if recent.last().is_some_and(|s| s.passed()) {
                            TEAL
                        } else {
                            color
                        }))
                    })
                    .font_weight(FontWeight::SEMIBOLD),
                ),
        );
    }
    rail
}

pub(super) fn headings() -> Div {
    row()
        .mx_8()
        .pr_4()
        .h(px(32.))
        .flex_none()
        .bg(rgb(INK))
        .child(div().w(relative(AGENT)).pl_3().child(label("AGENT", STOCK)))
        .child(div().w(relative(TASK)).pl_5().child(label("TASK", STOCK)))
        .child(label("LATEST STEP", STOCK).pl_4())
        .child(div().flex_1())
        .child(label("CLICK A STOP   ↓", STOCK))
}

pub(super) fn color(w: &Worker) -> u32 {
    [BLUE, RED, TEAL, 0x77551e][w.line_no % 4]
}
pub(super) fn progress(stops: &[Step<'_>], data: &Snapshot, now: i64) -> (String, String) {
    let latest = stops.last().copied();
    let (step, mut status) = latest
        .map(|s| s.detail(data, now))
        .unwrap_or_else(|| ("No step reported".into(), String::new()));
    if matches!(latest, Some(Step::Tool(..)))
        && let Some(Step::Record(e)) = stops.iter().rev().find(|s| matches!(s, Step::Record(_)))
    {
        status.push_str(&format!(
            "  /  Last: {} · {} · {}",
            Step::Record(e).caption(),
            e.repo,
            ago(now.saturating_sub(e.at.timestamp()))
        ));
    }
    (step, status)
}

pub(super) fn lane(
    w: &Worker,
    id: &str,
    data: &Snapshot,
    now: i64,
    cx: &mut Context<Leon>,
    selected: Option<&detail::Key>,
) -> Div {
    let open = Drill::new(id, w, detail::Key::Latest);
    let color = color(w);
    let stops = steps(w, id, data);
    let latest = stops.last().copied();
    let (step, status) = progress(&stops, data, now);
    let age = ago(now.saturating_sub(w.started));
    let who = if w.state == "Open" {
        format!("Opened {age}")
    } else {
        format!("{} · {age}", w.state)
    };
    let accent = if latest.is_some_and(Step::problem) {
        RUST
    } else if w.running.is_some() {
        TEAL
    } else {
        INK
    };
    let text = |s: String| {
        div()
            .text_size(px(21.))
            .line_height(px(26.))
            .when(selected.is_some(), |s| s.line_clamp(2))
            .font_weight(FontWeight::MEDIUM)
            .child(s)
    };
    col()
        .pr_4()
        .py_2()
        .gap_1()
        .flex_none()
        .border_b_1()
        .border_color(rgb(INK))
        .child(
            row()
                .id(SharedString::from(format!("agent-{id}")))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xebe6d7)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.drill = Some(open.clone());
                    cx.notify();
                }))
                .child(plate(w, who, selected.is_some()))
                .child(
                    col()
                        .w(relative(TASK))
                        .px_5()
                        .gap_1()
                        .child(
                            text(detail::task_row(w, id, data)).font_weight(FontWeight::SEMIBOLD),
                        )
                        .when(!w.declared && w.task != "No task declared", |s| {
                            s.child(label(format!("Session: {}", w.task), MUTED).text_size(px(12.)))
                        })
                        .child(git::strip(w)),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .pl_4()
                        .border_l_1()
                        .border_color(rgb(RULE))
                        .child(text(step).text_color(rgb(accent)))
                        .child(label(status, MUTED).text_size(px(12.))),
                )
                .child(title("↗").text_size(px(24.)).text_color(rgb(color))),
        )
        .child(track(w, &stops, color, id, cx, selected))
}
