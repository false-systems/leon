use super::*;
use crate::brief::Change;

const RED: u32 = 0xc43e17;
const GREEN: u32 = 0x235943;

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
            Self::Done => ("Done", GREEN),
            Self::Stuck => ("Stuck", RED),
            Self::Waiting => ("Needs you", RUST),
            Self::Open => ("Open", INK),
            Self::Unknown => ("Unknown", MUTED),
        }
    }
}

struct Leg {
    node: String,
    outcome: Outcome,
    why: String,
    detail: String,
    checkout: Option<usize>,
}
struct Task {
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
    let (outcome, why) = if let Some(reason) = holds
        .iter()
        .find(|s| !matches!(**s, "waiting for approval" | "checks pending"))
    {
        (Outcome::Stuck, *reason)
    } else if approval.is_some() || holds.contains(&"waiting for approval") {
        (Outcome::Waiting, "approval")
    } else if holds.contains(&"checks pending") {
        (Outcome::Open, "checking")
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
        checkout: Some(i),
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
            text,
            reference,
            legs,
        });
    }
    tasks.sort_by_key(|t| t.legs.iter().all(|l| l.outcome == Outcome::Done));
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

const STEP: f32 = 47.;
fn connectors(legs: &[Leg]) -> Div {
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
                    let mut path = PathBuilder::stroke(px(4.));
                    path.move_to(at(0.319, mid));
                    path.cubic_bezier_to(at(0.46, y), at(0.393, mid), at(0.386, y));
                    path.line_to(at(0.48, y));
                    if let Ok(p) = path.build() {
                        window.paint_path(p, rgb(INK));
                    }
                    let mut tail = PathBuilder::stroke(px(4.));
                    if *outcome == Outcome::Unknown {
                        tail = tail.dash_array(&[px(6.), px(6.)]);
                    }
                    tail.move_to(at(0.642, y));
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
                        circle(7., PAPER);
                    }
                    if *outcome == Outcome::Done {
                        let mut mark = PathBuilder::stroke(px(2.));
                        mark.move_to(center + point(px(-5.), px(0.)));
                        mark.line_to(center + point(px(-1.), px(4.)));
                        mark.line_to(center + point(px(5.), px(-4.)));
                        if let Ok(p) = mark.build() {
                            window.paint_path(p, rgb(PAPER));
                        }
                    } else if matches!(outcome, Outcome::Stuck | Outcome::Waiting) {
                        for x in [-4., 1.] {
                            window.paint_quad(fill(
                                Bounds::new(center + point(px(x), px(-4.)), size(px(3.), px(8.))),
                                rgb(PAPER),
                            ));
                        }
                    }
                }
            },
        )
        .size_full(),
    )
}

fn work_row(task: Task, i: usize, open: bool, linux: bool, cx: &mut Context<Leon>) -> Div {
    let height = (task.legs.len() as f32 * STEP + 18.).max(90.);
    let mut group = row()
        .relative()
        .flex_none()
        .min_h(px(height))
        .child(connectors(&task.legs))
        .child(
            col()
                .w(relative(0.30))
                .flex_none()
                .py_3()
                .gap_1()
                .child(
                    title(task.text.clone())
                        .text_size(px(22.))
                        .line_height(px(26.))
                        .line_clamp(2),
                )
                .when(task.legs.len() > 1, |s| {
                    s.child(label("SAME BRANCH NAME", MUTED))
                }),
        );
    let mut nodes = col().absolute().left(relative(0.49)).w(relative(0.142));
    let mut results = col().absolute().left(relative(0.81)).w(relative(0.19));
    for leg in &task.legs {
        let (word, color) = leg.outcome.label();
        nodes = nodes.child(
            row()
                .h(px(STEP))
                .justify_center()
                .child(title(leg.node.clone()).text_size(px(17.)).truncate()),
        );
        results = results.child(
            col()
                .h(px(STEP))
                .justify_center()
                .child(title(word).text_size(px(19.)).text_color(rgb(color)))
                .child(label(leg.why.clone(), MUTED).truncate()),
        );
    }
    group = group.child(nodes).child(results);
    let mut block = col()
        .border_b_1()
        .border_color(rgb(RULE))
        .flex_none()
        .child(
            group
                .id(("task", i))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xe9e2d3)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.brief.open_row = if open { None } else { Some(i) };
                    cx.notify();
                })),
        );
    if open {
        let mut details = col().gap_2().pb_4().pt_2().flex_none();
        if let Some(source) = task.reference {
            details = details.child(label(format!("GIT MERGE SOURCE   /   {source}"), MUTED));
        }
        for leg in task.legs {
            let mut detail = leg.detail;
            if matches!(
                leg.outcome,
                Outcome::Stuck | Outcome::Waiting | Outcome::Open
            ) {
                detail.push_str(if linux {
                    "\nOn the Linux laptop, check this branch with sykli status."
                } else {
                    "\nOn this Mac, check this branch with sykli status."
                });
            }
            let mut item = row()
                .gap_4()
                .flex_none()
                .child(title(leg.node).w(relative(0.18)))
                .child(div().text_size(px(16.)).flex_1().min_w_0().child(detail));
            if let Some(idx) = leg.checkout {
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
        }
        block = block.child(details);
    }
    block
}
pub(super) fn page(
    data: &Brief,
    partial: bool,
    linux: bool,
    state: &State,
    cx: &mut Context<Leon>,
) -> Div {
    let mut tasks = graph(data);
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
            text: route.text,
            reference: None,
            legs: vec![Leg {
                node: "Sykli".into(),
                outcome: status,
                why: route.status.into(),
                detail: route.detail,
                checkout: None,
            }],
        });
    }
    let mut page = col().flex_none().pt_4();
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
        page = page.child(
            row()
                .pb_3()
                .border_b_2()
                .border_color(rgb(INK))
                .child(title("Work").text_size(px(34.)).w(relative(0.49)))
                .child(
                    label("CONNECTED TO", MUTED)
                        .w(relative(0.142))
                        .text_center(),
                )
                .child(div().flex_1())
                .child(label("OUTCOME", MUTED).w(relative(0.19))),
        );
    }
    let count = tasks.len();
    for (i, task) in tasks.into_iter().enumerate() {
        page = page.child(work_row(task, i, state.open_row == Some(i), linux, cx));
    }
    if !proposals.is_empty() {
        page = page.child(
            row()
                .gap_4()
                .pt_5()
                .pb_2()
                .child(title("Needs you").text_size(px(22.)))
                .child(label("OHJAA", MUTED)),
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
                    .hover(|s| s.bg(rgb(0xe9e2d3)))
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
                            "Review with ohjaa review on this Mac."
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
                id: "a".into(),
                subject: "#42 · fix thing".into(),
                stamp: "12:30".into(),
                merged_tip: Some("tip".into()),
                merge_ref: Some(source.into()),
            }],
        }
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
}
