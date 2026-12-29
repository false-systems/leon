use super::*;
use crate::brief::Change;

const SILVER: u32 = 0xc8c9c6;
const LIGHT: u32 = 0xfffef9;
const STOP: u32 = 0xff8061;
const AMBER: u32 = 0xf6cb80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    Stuck,
    Waiting,
    Open,
    Unknown,
}
impl Outcome {
    fn label(self) -> (&'static str, u32) {
        match self {
            Self::Done => ("Done", LIGHT),
            Self::Stuck => ("Stuck", STOP),
            Self::Waiting => ("Needs you", AMBER),
            Self::Open => ("Open", LIGHT),
            Self::Unknown => ("Unknown", SILVER),
        }
    }
}

struct Leg {
    store: Option<String>,
    node: String,
    outcome: Outcome,
    why: String,
    detail: String,
    checkout: Option<(usize, usize)>,
}
struct Task {
    also: Option<String>,
    work: Option<String>,
    text: String,
    reference: Option<String>,
    legs: Vec<Leg>,
}

fn heading(change: &Change) -> String {
    let Some(source) = &change.merge_ref else {
        return change.subject.clone();
    };
    let topic = source
        .split_once('/')
        .map_or(source.as_str(), |(_, branch)| branch);
    let mut name = if let Some(feature) = topic.strip_prefix("feat/") {
        format!("Add {feature}")
    } else {
        topic.to_owned()
    }
    .replace(['-', '_', '/'], " ");
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    name
}

fn leg(data: &Brief, i: usize, j: usize) -> Leg {
    let repo = &data.repos[i];
    let key = format!("{} / {}", repo.name, repo.branch);
    let change = repo.changes.get(j);
    let mut detail = change.map_or_else(
        || "Git history unavailable".to_string(),
        |c| format!("{}  ·  {} UTC", c.subject, c.stamp),
    );
    let mut node = repo.name.clone();
    if let Some(c) = change.filter(|c| c.merge_ref.is_some())
        && let Some((number, _)) = c.subject.split_once(" · ")
    {
        node.push_str(&format!("  {number}"));
    }
    // Only the checked-out revision owns today's blockers. An older
    // merge on its first-parent chain does not inherit them.
    let prefix = format!("{key}: ");
    let holds: Vec<_> = data
        .blocked
        .iter()
        .filter(|_| j == 0)
        .filter_map(|s| s.strip_prefix(&prefix))
        .flat_map(|s| s.split(" · "))
        .collect();
    let approval = data
        .decisions
        .iter()
        .filter(|_| j == 0)
        .find(|(name, _)| name.strip_suffix("  /  Sykli") == Some(key.as_str()));
    if !holds.is_empty() {
        detail.push_str(&format!("\n{key}: {}", holds.join(" · ")));
    }
    if let Some((_, reason)) = approval {
        detail.push_str(&format!("\n{reason}"));
    }
    let (outcome, why) = if let Some(reason) = holds.iter().find(|s| {
        !matches!(
            **s,
            "waiting for approval" | "checks pending" | "partial proof" | "proof stale"
        )
    }) {
        (Outcome::Stuck, *reason)
    } else if approval.is_some() || holds.contains(&"waiting for approval") {
        (Outcome::Waiting, "approval")
    } else if holds.contains(&"checks pending") {
        (Outcome::Open, "checking")
    } else if let Some(reason) = holds
        .iter()
        .find(|s| matches!(**s, "partial proof" | "proof stale"))
    {
        (Outcome::Open, *reason)
    // If the jth ancestor were not in base, at least j+1 commits
    // (the whole path back to it) would be ahead of base.
    } else if change.is_some() && repo.ahead.is_some_and(|ahead| ahead <= j as u64) {
        (
            Outcome::Done,
            if change.is_some_and(|c| c.merged_tip.is_some()) {
                "merged into base"
            } else {
                "in fetched base"
            },
        )
    } else if j != 0 || !repo.status_known || change.is_none() || repo.ahead.is_none() {
        (Outcome::Unknown, "base unconfirmed")
    } else {
        (Outcome::Open, "not at base")
    };
    Leg {
        store: None,
        node,
        outcome,
        why: if outcome == Outcome::Stuck
            && (approval.is_some() || holds.contains(&"waiting for approval"))
        {
            format!("approval + {why}")
        } else {
            why.to_string()
        },
        detail,
        checkout: Some((i, j)),
    }
}

fn graph(data: &Brief) -> Vec<Task> {
    let mut tasks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Start from one tip per checkout. A matching earlier merge can be
    // visible on another tip's path, but only with the full source ref.
    for (i, repo) in data.repos.iter().enumerate() {
        let head = repo.changes.first();
        let reference = head.and_then(|c| c.merge_ref.clone());
        let mut legs = vec![];
        if let Some(source) = &reference {
            if !seen.insert(source.clone()) {
                continue;
            }
            for (k, other) in data.repos.iter().enumerate() {
                if let Some(j) = other
                    .changes
                    .iter()
                    .position(|c| c.merge_ref.as_ref() == Some(source))
                {
                    legs.push(leg(data, k, j));
                }
            }
        } else {
            legs.push(leg(data, i, 0));
        }
        let text = head
            .map(heading)
            .unwrap_or_else(|| format!("{} checkout", repo.name));
        tasks.push(Task {
            also: None,
            work: None,
            text,
            reference,
            legs,
        });
    }
    tasks.sort_by_key(|t| t.legs.iter().all(|l| l.outcome == Outcome::Done));
    tasks
}
// A newer check can supersede an earlier check, not a blocking review.
// Each lane is ordered newest first, on the same recorded revision only.
fn recorded_hold(rows: &[&Event], recent: &Event) -> Option<&'static str> {
    for kind in ["review.verdict", "check.finished"] {
        let mut lane = rows.iter().copied().filter(|e| {
            e.repo == recent.repo
                && e.kind == kind
                && (if recent.commit.is_empty() {
                    !recent.tree.is_empty() && e.tree == recent.tree
                } else {
                    e.commit == recent.commit
                })
        });
        let Some(latest) = lane.next() else { continue };
        for e in std::iter::once(latest).chain(lane.take_while(|e| e.at == latest.at)) {
            match e.status.as_str() {
                "blocking" => return Some("recorded block"),
                "failed" | "errored" | "blocked" => return Some("recorded failure"),
                _ => (),
            }
        }
    }
    None
}

// A work ID joins observations, not proof. Only a named revision can borrow
// an outcome from Git; never attach a checkout by time, name or matching files.
fn by_work(data: &Brief, events: &[Event], local: Option<&Snapshot>) -> Vec<Task> {
    let mut tasks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut covered = std::collections::HashSet::new();
    for first in events.iter().filter(|e| !e.work.is_empty()) {
        if !seen.insert(&first.work) {
            continue;
        }
        let rows: Vec<_> = events.iter().filter(|e| e.work == first.work).collect();
        let mut text = local.and_then(|s| s.titles.get(&first.work)).cloned();
        let mut legs = vec![];
        let mut repos = std::collections::HashSet::new();
        for row in &rows {
            if !repos.insert(&row.repo) {
                continue;
            }
            let recent = rows
                .iter()
                .copied()
                .find(|e| e.repo == row.repo && e.kind != "work.started")
                .unwrap_or(row);
            let revision = data.repos.iter().enumerate().find_map(|(i, r)| {
                if r.name != row.repo || recent.commit.is_empty() {
                    return None;
                }
                r.changes
                    .iter()
                    .position(|c| {
                        c.id == recent.commit || c.merged_tip.as_ref() == Some(&recent.commit)
                    })
                    .map(|j| (i, j))
            });
            let mut item = if let Some((i, j)) = revision {
                let change = &data.repos[i].changes[j];
                // The work inspector only lists tagged events. Keep the
                // checkout inspector if it has additional evidence.
                if !local.is_some_and(|s| {
                    records::Records::read(s, &row.repo, change)
                        .rows
                        .iter()
                        .any(|(e, _)| e.work != first.work)
                }) {
                    covered.insert((i, j));
                }
                text.get_or_insert_with(|| heading(change));
                leg(data, i, j)
            } else {
                let why = match recent.status.as_str() {
                    "failed" => "last check failed",
                    "blocking" => "review blocked",
                    "blocked" => "check blocked",
                    "errored" => "check error",
                    "accepted" => "decision recorded",
                    "merged" => "merge recorded",
                    "proposed" => "proposal recorded",
                    "started" => "session started",
                    "traced" => "commit traced",
                    "fine" => "reviewed",
                    "look" => "review flagged",
                    "partial" => "partial checks",
                    "passed" => "checks passed",
                    "cached" => "checks reused",
                    _ => "no current result",
                };
                let incomplete = local.is_some_and(|s| s.incomplete.contains(&recent.repo));
                let outcome = if incomplete {
                    Outcome::Unknown
                } else if matches!(
                    recent.status.as_str(),
                    "failed" | "blocked" | "errored" | "blocking"
                ) {
                    Outcome::Stuck
                } else {
                    Outcome::Open
                };
                Leg {
                    node: recent.repo.clone(),
                    outcome,
                    why: why.into(),
                    detail: format!(
                        "{} · {} UTC",
                        recent.headline(),
                        recent.at.format("%d %b %H:%M")
                    ),
                    checkout: None,
                    store: None,
                }
            };
            if local.is_none() {
                // Saved reports have no interactive event inspector. Keep
                // their observations separate from the checkout assessment.
                for e in rows.iter().filter(|e| e.repo == recent.repo) {
                    if revision.is_none() && std::ptr::eq(*e, recent) {
                        continue;
                    }
                    let result = e.headline();
                    item.detail
                        .push_str(&format!("\n{} UTC · {result}", e.at.format("%d %b %H:%M")));
                }
            }
            if matches!(
                item.outcome,
                Outcome::Open | Outcome::Unknown | Outcome::Waiting
            ) && !local.is_some_and(|s| s.incomplete.contains(&recent.repo))
                && let Some(reason) = recorded_hold(&rows, recent)
            {
                item.why = if item.outcome == Outcome::Waiting {
                    format!("approval + {}", reason.trim_start_matches("recorded "))
                } else {
                    reason.to_owned()
                };
                item.outcome = Outcome::Stuck;
            }
            if item.why == "no proof for this commit" {
                item.why = "commit lacks proof".into();
            }
            item.store = Some(recent.repo.clone());
            legs.push(item);
        }
        let text = text
            .or_else(|| {
                local
                    .and_then(|s| rows.iter().find_map(|e| s.subjects.get(e)))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("Work {}", &first.work[4..12]));
        tasks.push(Task {
            also: None,
            text,
            work: Some(first.work.clone()),
            reference: None,
            legs,
        });
    }
    for mut task in graph(data) {
        task.legs
            .retain(|l| l.checkout.is_none_or(|key| !covered.contains(&key)));
        if let [leg] = task.legs.as_slice()
            && let Some((i, j)) = leg.checkout
            && let Some(change) = data.repos[i].changes.get(j)
            && j != 0
        {
            task.text = change.subject.clone();
        }
        if !task.legs.is_empty() {
            tasks.push(task);
        }
    }
    tasks
}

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
        if data.repos.iter().any(|r| {
            name.strip_suffix("  /  Sykli") == Some(format!("{} / {}", r.name, r.branch).as_str())
        }) {
            continue;
        }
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
        if data
            .repos
            .iter()
            .any(|r| msg.starts_with(&format!("{} / {}: ", r.name, r.branch)))
        {
            continue;
        }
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
        list.push(Route {
            label: "Sykli".into(),
            text,
            detail: msg.clone(),
            status: "Blocked",
        });
    }
    list
}

// A continuous pleated backdrop. Keep the brightest folds dark enough
// for the silver captions, including when a pointer highlights a row.
fn backdrop() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let mut left = 0.;
            let mut i = 0;
            const FOLDS: [(f32, u32); 8] = [
                (17., 0x161719),
                (28., 0x38393a),
                (15., 0x212224),
                (23., 0x2d2e30),
                (14., 0x141517),
                (26., 0x333536),
                (31., 0x191a1c),
                (12., 0x2b2c2e),
            ];
            while left < w {
                let (width, color) = FOLDS[i];
                i = (i + 1) % FOLDS.len();
                let gradient = linear_gradient(
                    90.,
                    linear_color_stop(rgb(color), 0.),
                    linear_color_stop(rgb(FOLDS[i].1), 1.),
                );
                let origin = bounds.origin + point(px(left), px(0.));
                window.paint_quad(fill(
                    Bounds::new(origin, size(px(width.min(w - left)), bounds.size.height)),
                    gradient,
                ));
                left += width;
            }
            window.paint_quad(fill(
                bounds,
                linear_gradient(
                    180.,
                    linear_color_stop(rgba(0x0b0b0d00), 0.),
                    linear_color_stop(rgba(0x070709c0), 1.),
                ),
            ));
        },
    )
    .absolute()
    .size_full()
}

const STEP: f32 = 50.;
fn connectors(legs: &[Leg], linux: bool) -> Div {
    let outcomes = legs.iter().map(|l| l.outcome).collect::<Vec<_>>();
    div().absolute().size_full().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let mid = f32::from(bounds.size.height) * 0.5;
                let at = |x: f32, y: f32| bounds.origin + point(px(x * w), px(y));
                for (i, outcome) in outcomes.iter().enumerate() {
                    let y = mid + (i as f32 - (outcomes.len() - 1) as f32 * 0.5) * STEP;
                    let (_, color) = outcome.label();
                    let mut path = PathBuilder::stroke(px(3.));
                    path.move_to(at(0.319, mid));
                    path.cubic_bezier_to(at(0.385, y), at(0.356, mid), at(0.349, y));
                    if !linux {
                        path.move_to(at(0.557, y));
                        path.line_to(at(0.58, y));
                        path.move_to(at(0.669, y));
                        path.line_to(at(0.681, y));
                    }
                    if let Ok(p) = path.build() {
                        window.paint_path(p, rgb(SILVER));
                    }
                    let mut tail = PathBuilder::stroke(px(3.));
                    if *outcome == Outcome::Unknown {
                        tail = tail.dash_array(&[px(6.), px(6.)]);
                    }
                    tail.move_to(at(if linux { 0.557 } else { 0.77 }, y));
                    tail.line_to(at(0.788, y));
                    if let Ok(p) = tail.build() {
                        window.paint_path(p, rgb(color));
                    }
                    let center = at(0.788, y);
                    let mut circle = |r: f32, c| {
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    center - point(px(r), px(r)),
                                    size(px(2. * r), px(2. * r)),
                                ),
                                rgb(c),
                            )
                            .corner_radii(px(r)),
                        );
                    };
                    circle(10., color);
                    if matches!(outcome, Outcome::Open | Outcome::Unknown) {
                        circle(7., INK);
                    }
                    if *outcome == Outcome::Done {
                        let mut mark = PathBuilder::stroke(px(2.));
                        mark.move_to(center + point(px(-5.), px(0.)));
                        mark.line_to(center + point(px(-1.), px(4.)));
                        mark.line_to(center + point(px(5.), px(-4.)));
                        if let Ok(p) = mark.build() {
                            window.paint_path(p, rgb(INK));
                        }
                    } else if matches!(outcome, Outcome::Stuck | Outcome::Waiting) {
                        for x in [-4., 1.] {
                            window.paint_quad(fill(
                                Bounds::new(center + point(px(x), px(-4.)), size(px(3.), px(8.))),
                                rgb(INK),
                            ));
                        }
                    }
                }
            },
        )
        .size_full(),
    )
}

fn station(word: &'static str) -> Div {
    let color = match word {
        "Blocking" | "Error" | "Failed" | "Blocked" => STOP,
        "Mixed" | "Partial" | "Flagged" => AMBER,
        "—" | "Unknown" => SILVER,
        _ => LIGHT,
    };
    title(word)
        .text_size(px(14.))
        .text_color(rgb(color))
        .text_center()
        .w(relative(0.25))
}

fn work_row(
    task: Task,
    i: usize,
    open: bool,
    data: &Brief,
    history: Option<&Snapshot>,
    cx: &mut Context<Leon>,
) -> Div {
    let linux = history.is_none();
    let records = task
        .legs
        .iter()
        .map(|leg| {
            if let (Some(id), Some(repo)) = (&task.work, &leg.store) {
                let change = leg.checkout.map(|(i, j)| &data.repos[i].changes[j]);
                return Some(records::Records::for_work(history?, repo, id, change));
            }
            let (repo, change) = leg.checkout?;
            let r = &data.repos[repo];
            Some(records::Records::read(
                history?,
                &r.name,
                r.changes.get(change)?,
            ))
        })
        .collect::<Vec<_>>();
    let height = (task.legs.len() as f32 * STEP + 16.).max(94.);
    let mut group = row()
        .relative()
        .flex_none()
        .min_h(px(height))
        .child(connectors(&task.legs, linux))
        .child(
            col()
                .w(relative(0.30))
                .pl_6()
                .flex_none()
                .py_3()
                .gap_1()
                .child(
                    title(task.text.clone())
                        .font_family(DISPLAY_FACE)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(26.))
                        .line_height(px(32.))
                        .line_clamp(2),
                )
                .when_some(task.work.as_ref(), |s, id| {
                    s.child(label(format!("WORK   /   {}", &id[4..12]), SILVER))
                        .when_some(task.also.clone(), |s, also| {
                            s.child(label(also, AMBER).truncate())
                        })
                })
                .when(task.work.is_none() && task.legs.len() > 1, |s| {
                    s.child(label("SAME BRANCH NAME", SILVER))
                }),
        );
    let mut nodes = col().absolute().left(relative(0.39)).w(relative(0.38));
    let mut results = col().absolute().left(relative(0.81)).w(relative(0.19));
    for (leg, record) in task.legs.iter().zip(&records) {
        let (word, color) = leg.outcome.label();
        let mut line = row().h(px(STEP)).child(
            title(leg.node.clone())
                .text_size(px(18.))
                .text_center()
                .w(relative(0.44))
                .truncate(),
        );
        if !linux {
            line = line
                .child(div().w(relative(0.06)))
                .child(station(
                    record.as_ref().map_or("—", |r| r.result("check.finished")),
                ))
                .child(station(
                    record.as_ref().map_or("—", |r| r.result("review.verdict")),
                ));
        }
        nodes = nodes.child(line);
        results = results.child(
            col()
                .h(px(STEP))
                .justify_center()
                .child(title(word).text_size(px(19.)).text_color(rgb(color)))
                .child(label(leg.why.clone(), SILVER).truncate()),
        );
    }
    group = group.child(nodes).child(results);
    let mut block = col()
        .border_b_1()
        .border_color(rgba(0xfafaf749))
        .flex_none()
        .child(
            group
                .id(("task", i))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(0xfffffa0e)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.brief.open_row = if open { None } else { Some(i) };
                    cx.notify();
                })),
        );
    if open {
        let mut details = col()
            .gap_2()
            .py_4()
            .px_6()
            .bg(rgb(SLEEVE))
            .text_color(rgb(INK))
            .flex_none();
        if let Some(work) = task.work {
            let mut line = row().gap_4().child(label(work.clone(), MUTED));
            if !linux {
                line = line.child(button(
                    ("work-history", i),
                    "ALL EVENTS  →",
                    false,
                    cx,
                    move |v| {
                        v.switch(Tab::Work);
                        v.query = work.clone();
                        v.reset_filter();
                    },
                ));
            }
            details = details.child(line).child(title(task.text)).child(label(
                "Same declared work. Each outcome describes one checkout, not the whole goal.",
                MUTED,
            ));
        }
        if let Some(source) = task.reference {
            details = details.child(label(format!("GIT MERGE SOURCE   /   {source}"), MUTED));
        }
        if let Some(snapshot) = history {
            let mut note = "Check and review show recorded results for the same files, not proof for the commit. A dash means no match.".to_owned();
            let mut checks = records
                .iter()
                .flatten()
                .flat_map(|r| &r.rows)
                .filter(|(e, _)| e.kind == "check.finished")
                .peekable();
            if checks.peek().is_some()
                && !checks.any(|(e, _)| {
                    !snapshot.incomplete.contains(&e.repo)
                        && crate::event::parent(e, &snapshot.events).is_some()
                })
            {
                note.push_str(" No verified link from these checks to a session start.");
            }
            details = details.child(div().text_size(px(14.)).text_color(rgb(MUTED)).child(note));
        }
        for (leg, record) in task.legs.into_iter().zip(records) {
            let mut detail = leg.detail;
            if let (Some(snapshot), Some(r)) = (history, &record)
                && let Some(subject) = r.rows.iter().find_map(|(e, at)| {
                    (*at == records::At::Tip)
                        .then(|| snapshot.subjects.get(e))
                        .flatten()
                })
            {
                detail = format!("{subject}\n{detail}");
            }
            if leg.checkout.is_some()
                && matches!(
                    leg.outcome,
                    Outcome::Stuck | Outcome::Waiting | Outcome::Open
                )
            {
                detail.push_str(if linux {
                    "\nOn the Linux laptop, check this branch with sykli status."
                } else {
                    "\nCheck this branch locally with sykli status."
                });
            }
            let mut item = row()
                .gap_4()
                .flex_none()
                .child(title(leg.node).w(relative(0.18)))
                .child(div().text_size(px(16.)).flex_1().min_w_0().child(detail));
            if let Some((idx, _)) = leg.checkout {
                item = item.child(button(
                    ("inspect", idx),
                    "CHECKOUT  →",
                    false,
                    cx,
                    move |v| {
                        v.brief.checkouts = true;
                        v.brief.select(Focus::Checkout(idx));
                    },
                ));
            }
            details = details.child(item);
            if let Some(record) = record {
                for (e, at) in record.rows {
                    let repo = e.repo.clone();
                    let id = e.id.clone();
                    details = details.child(
                        row()
                            .id(SharedString::from(format!("event-{repo}:{}", e.id)))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xe4ddca)))
                            .gap_4()
                            .child(
                                label(e.at.format("%d %b %H:%M UTC").to_string(), MUTED)
                                    .w(relative(0.18)),
                            )
                            .child(div().text_size(px(15.)).flex_1().child(e.headline()))
                            .child(label(at.label(e, record.tree), MUTED))
                            .child(label("EVENT  →", RUST))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_event(&repo, &id);
                                cx.notify();
                            })),
                    );
                }
            }
        }
        block = block.child(details);
    }
    block
}
pub(super) fn page(
    data: &Brief,
    partial: bool,
    linux: bool,
    view: &Leon,
    cx: &mut Context<Leon>,
) -> Div {
    let state = &view.brief;
    let history = (!linux).then_some(&view.data);
    let events = if linux {
        state.laptop.as_ref().map_or(&[][..], |l| l.work.as_slice())
    } else {
        &view.data.events
    };
    let mut tasks = by_work(data, events, history);
    // WP-13 (leon#11): the open-PR status of each checked-out branch rides
    // its tip leg's detail — composed at the Express refresh
    // (src/ui/briefing.rs), not in shared code, so the offline Linux
    // reporter makes no network read. Local lines never render against a
    // saved report. A verdict appears only from a record that parsed and
    // validated; a failed read says unknown.
    if !linux {
        for task in &mut tasks {
            for leg in &mut task.legs {
                if let Some((i, 0)) = leg.checkout
                    && let Some(lines) = state.pr_lines.get(i)
                {
                    for line in lines {
                        leg.detail.push_str(&format!("\n{line}"));
                    }
                }
            }
        }
    }
    if let Some(laptop) = &state.laptop {
        let other = if linux {
            &view.data.events
        } else {
            &laptop.work
        };
        for task in &mut tasks {
            if let Some(id) = &task.work
                && other.iter().any(|e| e.work == *id)
            {
                task.also = Some(if linux {
                    if let Some(title) = view.data.titles.get(id) {
                        task.text = title.clone();
                        format!("ALSO ON {LOCAL} · LOCAL TITLE")
                    } else {
                        format!("ALSO ON {LOCAL}")
                    }
                } else {
                    format!("ALSO ON {}", laptop.host)
                });
            }
        }
    }
    let mut proposals = vec![];
    for route in routes(data) {
        if route.status == "Proposal" {
            proposals.push(route);
            continue;
        }
        let status = if route.status == "Approval" {
            Outcome::Waiting
        } else {
            Outcome::Stuck
        };
        tasks.push(Task {
            also: None,
            work: None,
            text: route.text,
            reference: None,
            legs: vec![Leg {
                store: None,
                node: "Sykli".into(),
                outcome: status,
                why: route.status.into(),
                detail: route.detail,
                checkout: None,
            }],
        });
    }
    let count = tasks.len();
    let mut page = col().flex_none().pt_2();
    if tasks.is_empty() {
        page = page.child(
            title(if partial {
                "Work reports incomplete"
            } else {
                "No recent changes"
            })
            .text_size(px(32.))
            .py_4(),
        );
    } else {
        let mut plate = col()
            .relative()
            .flex_none()
            .bg(rgb(INK))
            .text_color(rgb(LIGHT))
            .child(backdrop())
            .child(
                row()
                    .pt_3()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgba(0xfafaf749))
                    .child(label("W O R K", LIGHT).pl_6().w(relative(0.39)))
                    .child(
                        label("R E P O   /   P R", SILVER)
                            .w(relative(0.1672))
                            .text_center(),
                    )
                    .when(!linux, |h| {
                        h.child(div().w(relative(0.0228)))
                            .child(label("C H E C K", SILVER).w(relative(0.095)).text_center())
                            .child(
                                label("R E V I E W", SILVER)
                                    .w(relative(0.095))
                                    .text_center(),
                            )
                    })
                    .child(div().flex_1())
                    .child(label("O U T C O M E", SILVER).w(relative(0.19))),
            );
        for (i, task) in tasks.into_iter().enumerate() {
            plate = plate.child(work_row(
                task,
                i,
                state.open_row == Some(i),
                data,
                history,
                cx,
            ));
        }
        page = page.child(plate);
    }
    if !proposals.is_empty() {
        page = page.child(
            row()
                .gap_4()
                .pt_5()
                .pb_2()
                .child(
                    title("Needs you")
                        .text_size(px(23.))
                        .font_family(DISPLAY_FACE)
                        .font_weight(FontWeight::NORMAL),
                )
                .child(div().h(px(1.)).bg(rgb(RULE)).flex_1()),
        );
        for (i, item) in proposals.into_iter().enumerate() {
            let index = count + i;
            let open = state.open_row == Some(index);
            page = page.child(
                row()
                    .id(("proposal", i))
                    .gap_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(RULE))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0xe9e8e4)))
                    .child(label(item.label, MUTED).w(relative(0.18)).truncate())
                    .child(
                        div()
                            .text_size(px(16.))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(item.text),
                    )
                    .child(label(if open { "CLOSE" } else { "REVIEW  →" }, RUST))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.brief.open_row = if open { None } else { Some(index) };
                        cx.notify();
                    })),
            );
            if open {
                page = page
                    .child(div().py_3().text_size(px(16.)).child(item.detail))
                    .child(
                        title(if linux {
                            "Review with ohjaa review on the Linux laptop."
                        } else {
                            "Run ohjaa review locally."
                        })
                        .pb_3(),
                    );
            }
        }
    }
    page
}
#[cfg(test)]
mod tests {
    use super::{Brief, routes};
    use super::{Change, Outcome, Repo, graph};
    fn repo(name: &str, source: &str) -> Repo {
        Repo {
            name: name.into(),
            branch: "main".into(),
            review: "at-base".into(),
            approval: "at-base".into(),
            proof: "proven".into(),
            status_known: true,
            ahead: Some(0),
            changes: vec![Change {
                tree: "tree".into(),
                id: "a".into(),
                subject: "#42 · fix thing".into(),
                stamp: "12:30".into(),
                merged_tip: Some("tip".into()),
                merge_ref: Some(source.into()),
            }],
        }
    }

    #[test]
    fn a_saved_blocking_verdict_is_visible_even_when_the_check_passed() {
        let mut r = repo("demo", "team/branch");
        r.ahead = None;
        let b = Brief {
            repos: vec![r],
            ..Default::default()
        };
        let e = super::Event {
            repo: "demo".into(),
            work: "wid.0123456789abcdef0123456789abcdef".into(),
            kind: "review.verdict".into(),
            status: "blocking".into(),
            commit: "tip".into(),
            ..Default::default()
        };
        let check = super::Event {
            kind: "check.finished".into(),
            status: "passed".into(),
            at: e.at + chrono::Duration::seconds(1),
            ..e.clone()
        };
        let tasks = super::by_work(&b, &[check.clone(), e.clone()], None);
        let row = &tasks[0].legs[0];
        assert_eq!(row.outcome, Outcome::Stuck);
        assert!(row.detail.contains("blocking"));
        let mut b = b;
        b.blocked.push("demo / main: waiting for approval".into());
        let tasks = super::by_work(&b, &[check.clone(), e.clone()], None);
        assert_eq!(tasks[0].legs[0].outcome, Outcome::Stuck);
        assert!(tasks[0].legs[0].why.contains("approval"));
        b.blocked.clear();
        let fine = super::Event {
            status: "fine".into(),
            at: check.at + chrono::Duration::seconds(1),
            ..e.clone()
        };
        let tasks = super::by_work(&b, &[fine, check, e.clone()], None);
        assert_eq!(tasks[0].legs[0].outcome, Outcome::Unknown);
        let merged = super::Event {
            kind: "land.merged".into(),
            status: "merged".into(),
            commit: "old".into(),
            ..e
        };
        let tasks = super::by_work(&b, &[merged], None);
        assert!(tasks[0].legs[0].detail.contains("Merge observed"));
    }

    #[test]
    fn declared_work_connects_unrelated_branches_but_not_other_sessions_or_unverified_trees() {
        let b = Brief {
            repos: vec![repo("a", "team/new"), repo("b", "team/other")],
            ..Default::default()
        };
        let id = "wid.0123456789abcdef0123456789abcdef";
        let mut history = super::Snapshot::default();
        history.titles.insert(id.into(), "Fix login".into());
        let event = super::Event {
            repo: "a".into(),
            work: id.into(),
            kind: "review.verdict".into(),
            commit: "tip".into(),
            tree: "different".into(),
            status: "fine".into(),
            ..Default::default()
        };
        history.events = vec![
            event.clone(),
            super::Event {
                repo: "b".into(),
                ..event.clone()
            },
            super::Event {
                repo: "a".into(),
                work: "wid.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                commit: String::new(),
                kind: "check.finished".into(),
                status: "failed".into(),
                ..event
            },
        ];
        let tasks = super::by_work(&b, &history.events, Some(&history));
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].text, "Fix login");
        assert_eq!(tasks[0].legs.len(), 2);
        assert_eq!(tasks[1].legs[0].outcome, Outcome::Stuck);
        let r = super::records::Records::for_work(&history, "a", id, Some(&b.repos[0].changes[0]));
        assert_eq!(r.result("review.verdict"), "—");
        assert_eq!(r.rows.len(), 1);
    }
    #[test]
    fn checkout_keeps_untagged_file_evidence_separate_from_declared_work() {
        let b = Brief {
            repos: vec![repo("a", "team/fix")],
            ..Default::default()
        };
        let mut history = super::Snapshot::default();
        history.events.push(super::Event {
            repo: "a".into(),
            commit: "tip".into(),
            work: "wid.0123456789abcdef0123456789abcdef".into(),
            ..Default::default()
        });
        history.events.push(super::Event {
            repo: "a".into(),
            tree: "tree".into(),
            kind: "check.finished".into(),
            status: "failed".into(),
            ..Default::default()
        });
        let tasks = super::by_work(&b, &history.events, Some(&history));
        assert_eq!(tasks.len(), 2);
        assert!(tasks[1].work.is_none());
        assert_eq!(tasks[1].legs[0].checkout, Some((0, 0)));
        let change = &b.repos[0].changes[0];
        let records = super::records::Records::read(&history, "a", change);
        assert_eq!(records.result("check.finished"), "Failed");
    }

    #[test]
    fn remaining_earlier_merge_has_its_own_subject_when_the_tip_is_covered() {
        let mut other = repo("b", "team/new");
        other.changes.extend(repo("b", "team/fix").changes);
        other.changes[1].subject = "#99 · repair cache".into();
        let b = Brief {
            repos: vec![repo("a", "team/fix"), other],
            ..Default::default()
        };
        let event = super::Event {
            repo: "a".into(),
            commit: "tip".into(),
            work: "wid.0123456789abcdef0123456789abcdef".into(),
            ..Default::default()
        };
        let tasks = super::by_work(&b, &[event], None);
        let earlier = tasks
            .iter()
            .find(|t| t.legs[0].checkout == Some((1, 1)))
            .unwrap();
        assert_eq!(earlier.text, "#99 · repair cache");
    }

    #[test]
    fn exact_source_connects_only_real_matches_and_limits_failures_to_the_tip() {
        let mut b = Brief::default();
        let a = repo("a", "team/fix/one");
        let mut c = repo("c", "team/fix/other");
        c.changes.extend(repo("c", "team/fix/one").changes);
        b.repos = vec![a, c, repo("d", "other/fix/one"), repo("e", "team/fix-one")];
        b.blocked.push("c / main: checks failed".into());
        let tasks = graph(&b);
        assert_eq!(tasks.len(), 4);
        let shared = tasks
            .iter()
            .find(|t| t.reference.as_deref() == Some("team/fix/one"))
            .unwrap();
        assert_eq!(shared.legs.len(), 2);
        assert!(shared.legs.iter().all(|l| l.outcome == Outcome::Done));
        assert_eq!(tasks[0].legs[0].outcome, Outcome::Stuck);
    }
    #[test]
    fn older_merge_is_unknown_when_the_tip_is_ahead_and_its_own_placement_is_unproven() {
        let mut b = Brief::default();
        let mut a = repo("a", "team/new");
        a.review = "fine".into();
        a.approval = "not-needed".into();
        a.ahead = Some(2);
        a.changes.extend(repo("a", "team/old").changes);
        b.repos.push(a);
        assert_eq!(super::leg(&b, 0, 1).outcome, Outcome::Unknown);
        b.repos[0].ahead = Some(1);
        assert_eq!(super::leg(&b, 0, 1).outcome, Outcome::Done);
    }

    #[test]
    fn a_failure_does_not_hide_personal_approval() {
        let mut b = Brief::default();
        b.repos.push(repo("a", "team/new"));
        b.blocked
            .push("a / main: checks failed · waiting for approval".into());
        b.decisions
            .push(("a / main  /  Sykli".into(), "Approval required".into()));
        let item = super::leg(&b, 0, 0);
        assert_eq!(item.outcome, Outcome::Stuck);
        assert!(item.why.contains("approval"));
    }
    #[test]
    fn passing_checks_do_not_mean_done_when_the_base_is_unknown() {
        let mut b = Brief::default();
        let mut r = repo("a", "team/fix/one");
        r.review.clear();
        r.approval.clear();
        r.ahead = None;
        b.repos.push(r);
        assert_eq!(graph(&b)[0].legs[0].outcome, Outcome::Unknown);
    }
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

    #[test]
    fn historical_occurrences_never_become_proof_or_permission() {
        let mut b = Brief::default();
        b.repos.push(Repo {
            name: "a".into(),
            branch: "main".into(),
            changes: vec![Change {
                tree: "tree".into(),
                id: "tip".into(),
                subject: "subject".into(),
                stamp: "12:30".into(),
                merged_tip: None,
                merge_ref: None,
            }],
            ..Default::default()
        });
        let work = "wid.0123456789abcdef0123456789abcdef";
        let event = |kind: &str, status: &str, commit: &str, at: i64| super::Event {
            repo: "a".into(),
            work: work.into(),
            kind: kind.into(),
            status: status.into(),
            commit: commit.into(),
            tree: "tree".into(),
            at: chrono::DateTime::from_timestamp(at, 0).unwrap(),
            ..Default::default()
        };
        // The recorded revision matches the checkout, but the base is
        // unconfirmed: historical pass/review/merge occurrences stay display
        // detail and never produce a Done outcome.
        let events = vec![
            event("check.finished", "passed", "tip", 100),
            event("review.verdict", "fine", "tip", 101),
            event("land.merged", "merged", "tip", 102),
        ];
        let tasks = super::by_work(&b, &events, None);
        assert_eq!(tasks.len(), 1);
        let leg = &tasks[0].legs[0];
        assert_eq!(leg.outcome, Outcome::Unknown);
        assert_eq!(leg.why, "base unconfirmed");
        assert!(leg.detail.contains("Checks passed"));
        assert!(leg.detail.contains("Review found no concerns"));
        assert!(leg.detail.contains("Merge observed"));
        // On a revision the checkout cannot confirm, each recorded occurrence
        // stays an open observation, never proof, Done, or permission.
        for (first, why) in [(0, "checks passed"), (1, "reviewed"), (2, "merge recorded")] {
            let mut rotated = vec![
                event("check.finished", "passed", "old", 100),
                event("review.verdict", "fine", "old", 101),
                event("land.merged", "merged", "old", 102),
            ];
            rotated.rotate_left(first);
            let tasks = super::by_work(&b, &rotated, None);
            let work_task = tasks.iter().find(|t| t.work.is_some()).unwrap();
            assert_eq!(work_task.legs.len(), 1);
            assert_eq!(work_task.legs[0].outcome, Outcome::Open);
            assert_eq!(work_task.legs[0].why, why);
            assert!(tasks.iter().all(|t| t.legs.iter().all(|l| {
                !matches!(l.outcome, Outcome::Done | Outcome::Waiting)
                    && !l.why.contains("approval")
            })));
        }
    }

    #[test]
    fn pending_checks_are_open_and_failures_dominate() {
        let mut b = Brief::default();
        b.repos.push(repo("a", "team/new"));
        b.blocked.push("a / main: checks pending".into());
        let item = super::leg(&b, 0, 0);
        assert_eq!(item.outcome, Outcome::Open);
        assert_eq!(item.why, "checking");
        b.blocked[0] = "a / main: checks failed · checks pending".into();
        let item = super::leg(&b, 0, 0);
        assert_eq!(item.outcome, Outcome::Stuck);
        assert_eq!(item.why, "checks failed");
    }

    #[test]
    fn partial_and_stale_reasons_are_open_and_failures_dominate() {
        let mut b = Brief::default();
        b.repos.push(repo("a", "team/new"));
        for reason in ["partial proof", "proof stale"] {
            b.blocked.clear();
            b.blocked.push(format!("a / main: {reason}"));
            let item = super::leg(&b, 0, 0);
            assert_eq!(item.outcome, Outcome::Open, "{reason}");
            assert_eq!(item.why, reason, "{reason}");

            b.blocked[0] = format!("a / main: checks failed · {reason}");
            let item = super::leg(&b, 0, 0);
            assert_eq!(item.outcome, Outcome::Stuck, "{reason}");
            assert_eq!(item.why, "checks failed", "{reason}");
        }
    }
}
