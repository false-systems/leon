//! A session is the line. Stops are observations, not a required pipeline.
use super::*;

pub(super) const LIMIT: usize = 4;
const BLUE: u32 = 0x164fbb;
const RED: u32 = 0xde3b22;
const GOLD: u32 = 0xf5ae13;
const TEAL: u32 = 0x007564;
pub(super) const STOCK: u32 = 0xf7f3e8;

#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    Record(&'a Event),
    Tool(&'static str, i64, bool),
    Context(i64, &'a str, &'a str),
}
impl Step<'_> {
    fn time(self) -> i64 {
        match self {
            Self::Record(e) => e.at.timestamp(),
            Self::Tool(_, t, _) | Self::Context(t, ..) => t,
        }
    }
    fn caption(self) -> &'static str {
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
            Self::Tool(tool, _, false) => match tool {
                "Compiling" => "Compiler seen",
                "Checking code" => "Clippy seen",
                "Formatting" => "Rustfmt seen",
                "Running Cargo" => "Cargo seen",
                "Running Sykli" => "Sykli seen",
                other => other,
            },
            Self::Tool(tool, _, true) => tool,
            Self::Context(..) => "In scope",
        }
    }
    fn problem(self) -> bool {
        matches!(self,Self::Record(e) if e.problem())
    }
    fn detail(self, data: &Snapshot, now: i64) -> (String, String) {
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
            Self::Tool(tool, _, true) => (tool.into(), "Running now".into()),
            Self::Tool(tool, _, false) => (format!("Last: {tool}"), format!("Last seen {age}")),
            Self::Context(_, repo, subject) => (
                format!("In scope: {subject}"),
                format!("{repo} commit  /  {age}"),
            ),
        }
    }
}

pub(super) fn steps<'a>(w: &'a Worker, id: &str, data: &'a Snapshot) -> Vec<Step<'a>> {
    // Store order is newest first. At equal resolution prefer a recorded
    // outcome to an old sample. Never infer individual activity from a shared ID.
    let mut stops: Vec<_> = w
        .samples
        .iter()
        .enumerate()
        .map(|(i, &(t, name))| Step::Tool(name, t, i + 1 == w.samples.len() && w.running.is_some()))
        .collect();
    let events: Vec<_> = data
        .events
        .iter()
        .filter(|e| {
            e.operation == id && e.kind != "work.started" && e.at.timestamp() >= w.task_since
        })
        .take(LIMIT + 1)
        .map(Step::Record)
        .collect();
    if events.is_empty()
        && let Some((at, repo, subject)) = &w.nearby
        && *at >= w.task_since
        && w.running.is_none()
        && w.samples.last().is_none_or(|(t, _)| t <= at)
    {
        stops.push(Step::Context(*at, repo, subject));
    }
    stops.extend(events.into_iter().rev());
    stops.sort_by_key(|s| (matches!(s, Step::Tool(_, _, true)), s.time()));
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
            let r = height * 0.47;
            let sun = at(0.69, 0.50);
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
            polygon(&[(0., 1.), (0.26, 0.16), (0.52, 1.)], BLUE);
            polygon(&[(0.20, 1.), (0.43, 0.34), (0.66, 1.)], GOLD);
            polygon(&[(0., 0.62), (1., 0.62), (1., 1.), (0., 1.)], STOCK);
            for y in [0.62, 0.70, 0.78] {
                polygon(&[(0., y), (1., y), (1., y + 0.035), (0., y + 0.035)], INK);
            }
            polygon(&[(0., 1.), (0.66, 0.60), (0.73, 0.60), (0.52, 1.)], STOCK);
            for (x, color) in [(0.01, INK), (0.17, RED), (0.33, INK)] {
                let end = 0.66 + x * 0.13;
                polygon(
                    &[(x, 1.), (end, 0.62), (end + 0.016, 0.62), (x + 0.125, 1.)],
                    color,
                );
            }
        },
    )
    .size_full()
}

pub(super) fn header(cx: &mut Context<Leon>) -> Div {
    row()
        .mx_8()
        .h(px(100.))
        .flex_none()
        .gap_5()
        .child(
            div()
                .font_family("Futura")
                .font_weight(FontWeight::BOLD)
                .text_size(px(63.))
                .child("LEON"),
        )
        .child(
            col()
                .gap_1()
                .child(label("T R A N S", INK))
                .child(label("EXPRESS", INK)),
        )
        .child(div().flex_1().h(px(78.)).child(poster()))
        .child(
            col()
                .items_end()
                .child(label("NOW  /  THIS MAC", MUTED))
                .child(button("history", "HISTORY  →", false, cx, |v| {
                    v.switch(Tab::Briefing)
                })),
        )
}

fn track(w: &Worker, steps: &[Step<'_>], color: u32) -> Div {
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
    let marks = stops.clone();
    let line = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let at = |x: f32| bounds.origin + point(px(width * x), px(13.));
            for (i, pair) in marks.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let dashed = !a.2 || !b.2 || (i == 1 && omitted);
                let mut path = PathBuilder::stroke(px(if dashed { 2. } else { 5. }));
                if dashed {
                    path = path.dash_array(&[px(6.), px(6.)]);
                }
                path.move_to(at(a.0));
                path.line_to(at(b.0));
                if let Ok(p) = path.build() {
                    window.paint_path(p, rgb(if dashed { MUTED } else { color }));
                }
            }
            for (i, &(x, _, known, problem)) in marks.iter().enumerate() {
                let center = at(x);
                let last = i + 1 == marks.len();
                let c = if !known {
                    MUTED
                } else if problem {
                    INK
                } else {
                    color
                };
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
                let r = if last && known {
                    12.
                } else if problem {
                    10.
                } else {
                    8.
                };
                disc(r, c);
                disc(r - 3., STOCK);
                if problem {
                    let mut cross = PathBuilder::stroke(px(2.5));
                    for dy in [4., -4.] {
                        let delta = point(px(4.), px(dy));
                        cross.move_to(center - delta);
                        cross.line_to(center + delta);
                    }
                    if let Ok(p) = cross.build() {
                        window.paint_path(p, rgb(RED));
                    }
                } else if known && last {
                    disc(6., c);
                } else if known && i == 0 {
                    disc(4., c);
                }
            }
        },
    )
    .absolute()
    .size_full();
    let mut rail = div().relative().h(px(43.)).flex_none().child(line);
    for (x, word, known, problem) in stops {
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
                .top(px(27.))
                .text_center()
                .child(
                    label(
                        text,
                        if problem {
                            RUST
                        } else if known {
                            INK
                        } else {
                            MUTED
                        },
                    )
                    .font_weight(FontWeight::MEDIUM),
                ),
        );
    }
    rail
}

pub(super) fn headings() -> Div {
    row()
        .mx_8()
        .px_4()
        .h(px(32.))
        .flex_none()
        .bg(rgb(INK))
        .child(div().w(relative(0.20)).child(label("AGENT", STOCK)))
        .child(div().w(relative(0.47)).child(label("TASK", STOCK)))
        .child(label("LATEST STEP", STOCK))
}

pub(super) fn lane(w: &Worker, id: &str, data: &Snapshot, now: i64) -> Div {
    let color = [BLUE, RED, TEAL, 0x844995][w.line_no % 4];
    let stops = steps(w, id, data);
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
            .font_weight(FontWeight::MEDIUM)
            .child(s)
    };
    col()
        .px_4()
        .pt_3()
        .pb_2()
        .gap_1()
        .flex_none()
        .border_b_1()
        .border_color(rgb(INK))
        .child(
            row()
                .items_start()
                .child(
                    col()
                        .w(relative(0.20))
                        .pr_3()
                        .gap_1()
                        .child(
                            row()
                                .gap_2()
                                .child(div().w(px(10.)).h(px(22.)).bg(rgb(color)))
                                .child(text(w.agent.clone()).font_weight(FontWeight::BOLD)),
                        )
                        .child(label(who, MUTED)),
                )
                .child(
                    col()
                        .w(relative(0.47))
                        .pr_6()
                        .gap_1()
                        .child(text(w.task.clone()))
                        .child(label(w.place.clone(), MUTED)),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(text(step).text_color(rgb(accent)))
                        .child(label(status, MUTED)),
                ),
        )
        .child(track(w, &stops, color))
}
