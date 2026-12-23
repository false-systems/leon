pub use crate::raw::Event;

impl Event {
    pub fn name(&self) -> &'static str {
        match self.kind.as_str() {
            "work.started" => "Agent session",
            "check.finished" => "Check run",
            "review.verdict" => "Code review",
            "session.traced" => "Commit trace",
            "land.merged" => "Pull request",
            "knowledge.proposed" | "knowledge.accepted" => "Knowledge",
            _ => "Event",
        }
    }

    pub fn headline(&self) -> String {
        let agent = if self.agent.is_empty() {
            "An agent"
        } else {
            &self.agent
        };
        match self.kind.as_str() {
            "work.started" => format!("{agent} started a session"),
            "session.traced" if self.agent.is_empty() => {
                "Vessa linked a session to this commit".into()
            }
            "session.traced" => format!("Vessa linked a {agent} session to this commit"),
            "land.merged" if self.detail.is_empty() => "Merge observed".into(),
            "land.merged" => format!("Pull request {} merged", self.detail),
            "knowledge.proposed" => "New knowledge proposed".into(),
            "knowledge.accepted" => "Knowledge accepted".into(),
            _ => match self.status.as_str() {
                "fine" => "Review found no concerns",
                "look" => "Review flagged something to check",
                "blocking" => "Review found a blocking issue",
                "cached" => "Sykli reused a previous check result",
                "partial" => "Checks were incomplete",
                "errored" => "Sykli could not finish the checks",
                "blocked" => "Checks were blocked",
                "failed" => "Checks failed",
                "passed" => "Checks passed",
                _ => self.name(),
            }
            .into(),
        }
    }

    pub fn explanation(&self) -> &'static str {
        match self.status.as_str() {
            "started" => "Toimija recorded the start, not whether the agent is still running.",
            "traced" => "Vessa recorded a session reference, not what the agent said.",
            "look" => {
                "This was nonblocking. Open the Sykli review for this commit to see what the reviewer flagged."
            }
            "blocking" => {
                "The reviewer reported a blocker. Check the Sykli review for this commit before landing."
            }
            "fine" => "Sykli recorded a clean review. This does not say whether the change merged.",
            "passed" if self.commit.is_empty() => {
                "Sykli checked the files in this snapshot. The check did not name a commit."
            }
            "passed" => "Sykli recorded a pass for this revision, not necessarily the latest one.",
            "cached" => "The inputs matched a previous run. This was not a fresh execution.",
            "failed" | "errored" | "blocked" | "partial" => {
                "Inspect the Sykli run for this snapshot. The event does not include task logs."
            }
            "merged" => "Sykli recorded a merge into the named target branch.",
            "proposed" => {
                "A proposal alone does not mean someone accepted it. See Current for what applies now."
            }
            "accepted" => {
                "This was accepted at the recorded time. See Current for what still applies."
            }
            _ => "",
        }
    }

    pub fn problem(&self) -> bool {
        matches!(
            self.status.as_str(),
            "failed" | "blocked" | "errored" | "partial" | "blocking" | "look"
        )
    }

    pub fn summary(&self) -> String {
        match self.source.as_str() {
            "ohjaa" => self.detail.clone(),
            "toimija" => format!("{} · {}", self.agent, self.operation),
            "vessa" => format!("{} · {}", self.agent, short(&self.commit)),
            _ if !self.commit.is_empty() => format!("Commit {}", short(&self.commit)),
            _ => format!("Tree {}", short(&self.tree)),
        }
    }

    pub fn matches(&self, q: &str) -> bool {
        [
            &self.repo,
            &self.source,
            &self.kind,
            &self.status,
            &self.operation,
            &self.work,
            &self.agent,
            &self.session,
            &self.commit,
            &self.tree,
            &self.run,
            &self.id,
            &self.parent,
            &self.detail,
        ]
        .iter()
        .any(|s| s.to_lowercase().contains(q))
    }
}

pub fn short(s: &str) -> &str {
    s.get(..8).unwrap_or(s)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Link {
    Parent,
    Child,
    Shared(&'static str),
}

impl Link {
    pub fn reason(self, e: &Event) -> String {
        match self {
            Self::Parent => "Named as the parent by the selected event".into(),
            Self::Child => "Names the selected event as its parent".into(),
            Self::Shared("SAME COMMIT") => format!("Same commit · {}", short(&e.commit)),
            Self::Shared("SAME TREE") => format!("Same file snapshot · {}", short(&e.tree)),
            Self::Shared("SAME WORK") => format!("Same operation · {}", e.operation),
            Self::Shared("SHARED WORK") => format!("{} · {}", e.repo, e.work),
            Self::Shared("SAME TOPIC") => format!("Same Ohjaa topic · {}", e.topic),
            Self::Shared(_) => format!("Same agent session · {}", e.session),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Parent => "PARENT",
            Self::Child => "CHILD",
            Self::Shared(key) => key,
        }
    }
}

// One clone at a time. A shared key is context only, never a causal edge.
pub fn parent<'a>(e: &Event, events: &'a [Event]) -> Option<&'a Event> {
    let find = |id: &str| events.iter().find(|p| p.repo == e.repo && p.id == id);
    let p = find(&e.parent)?;
    let valid = match (e.kind.as_str(), p.kind.as_str()) {
        ("check.finished", "work.started") => !e.operation.is_empty() && e.operation == p.operation,
        ("session.traced", "check.finished") => {
            !e.run.is_empty()
                && e.run == p.run
                && e.operation == p.operation
                && e.detail.is_empty()
                && events
                    .iter()
                    .filter(|x| x.repo == e.repo && x.kind == "check.finished" && x.run == e.run)
                    .count()
                    == 1
                && parent(p, events).is_some()
        }
        ("knowledge.accepted", "knowledge.proposed") => p.topic == e.topic && p.detail == e.detail,
        _ => false,
    };
    valid.then_some(p)
}

pub fn link(a: &Event, b: &Event, events: &[Event], complete: bool) -> Option<Link> {
    let work = (!a.work.is_empty() && a.work == b.work).then_some(Link::Shared("SHARED WORK"));
    if a.repo != b.repo {
        return work;
    }
    if a.id == b.id {
        return None;
    }
    if complete {
        if a.parent == b.id && parent(a, events).is_some() {
            return Some(Link::Parent);
        }
        if b.parent == a.id && parent(b, events).is_some() {
            return Some(Link::Child);
        }
    }
    for (x, y, label) in [
        (&a.commit, &b.commit, "SAME COMMIT"),
        (&a.tree, &b.tree, "SAME TREE"),
        (&a.operation, &b.operation, "SAME WORK"),
        (&a.topic, &b.topic, "SAME TOPIC"),
        (&a.session, &b.session, "SAME SESSION"),
    ] {
        if !x.is_empty() && x == y {
            return Some(Link::Shared(label));
        }
    }
    work
}
