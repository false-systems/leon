use chrono::{DateTime, Utc};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub repo: String,
    pub id: String,
    pub at: DateTime<Utc>,
    pub source: String,
    pub kind: String,
    pub status: String,
    pub parent: String,
    pub operation: String,
    pub session: String,
    pub agent: String,
    pub commit: String,
    pub tree: String,
    pub run: String,
    pub topic: String,
    pub detail: String,
}

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('.')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.@+".contains(&c))
}

fn digest(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn key(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| token(s))
}

impl Event {
    pub fn parse(repo: &str, machine: bool, v: &Value) -> Option<Self> {
        let kind = v["type"].as_str()?;
        let source = v["source"].as_str()?;
        if (source == "ohjaa") != machine
            || v["schema_id"] != format!("sdlc.{kind}")
            || v["schema_version"] != "1"
            || !matches!(
                v["severity"].as_str()?,
                "debug" | "info" | "warning" | "error" | "critical"
            )
            || v.get("enrichment_state").is_some_and(|s| s != "raw")
        {
            return None;
        }
        let d = &v["data"];
        let keys = match v.get("correlation_keys") {
            Some(k) => k.as_array()?.iter().map(key).collect::<Option<Vec<_>>>()?,
            None => vec![],
        };
        let mut e = Self {
            repo: repo.into(),
            id: key(&v["id"])?.into(),
            at: DateTime::parse_from_rfc3339(v["timestamp"].as_str()?)
                .ok()?
                .to_utc(),
            source: source.into(),
            kind: kind.into(),
            ..Self::default()
        };
        if !v["causation_id"].is_null() {
            e.parent = key(&v["causation_id"])?.into()
        }
        let hash = |field: &str| d[field].as_str().filter(|s| digest(s));
        let choice =
            |field: &str, options: &[&str]| d[field].as_str().filter(|s| options.contains(s));
        e.status = match (source, kind) {
            ("toimija", "work.started") => {
                let op = key(&d["session"])?;
                if e.id != format!("work-{op}") || !keys.contains(&op) || !e.parent.is_empty() {
                    return None;
                }
                e.operation = op.into();
                if !d["program"].is_null() {
                    e.agent = key(&d["program"])?.into();
                }
                "started"
            }
            ("sykli", "check.finished") => {
                if !digest(&e.id) || e.id.len() != 64 {
                    return None;
                }
                e.tree = hash("tree")?.into();
                let dirty = d["dirty"].as_bool()?;
                if dirty {
                    e.detail = "Uncommitted tree".into();
                }
                if !d.get("commit")?.is_null() {
                    if dirty {
                        return None;
                    }
                    e.commit = hash("commit")?.into();
                }
                if !d.get("run")?.is_null() {
                    e.run = hash("run")?.into();
                    if e.run.len() != 64 {
                        return None;
                    }
                }
                if let Some(op) = e
                    .parent
                    .strip_prefix("work-")
                    .filter(|op| keys.contains(op))
                {
                    e.operation = op.into();
                }
                choice(
                    "outcome",
                    &[
                        "passed", "failed", "partial", "cached", "blocked", "errored",
                    ],
                )?
            }
            ("sykli", "review.verdict") => {
                e.commit = hash("commit")?.into();
                e.tree = hash("tree")?.into();
                e.detail = format!("Base {}", hash("base")?);
                if let [op] = keys.as_slice() {
                    e.operation = op.to_string();
                }
                choice("verdict", &["fine", "look", "blocking"])?
            }
            ("sykli", "land.merged") => {
                e.commit = hash("commit")?.into();
                let branch = d["target"].as_str()?;
                if !branch.split('/').all(token) {
                    return None;
                }
                e.detail = format!("#{} → {branch}", d["pr"].as_u64()?);
                "merged"
            }
            ("vessa", "session.traced") => {
                e.commit = hash("commit")?.into();
                e.agent = key(&d["agent"])?.into();
                e.session = key(&d["session"])?.into();
                if e.id != format!("{}-{}-{}", e.agent, e.session, e.commit)
                    || !keys.contains(&e.session.as_str())
                {
                    return None;
                }
                if let Some(op) = d.get("operation") {
                    let op = key(op)?;
                    if keys.contains(&op) {
                        e.operation = op.into();
                    } else {
                        e.detail = "Operation missing from correlation keys".into();
                    }
                }
                if let Some(run) = d.get("run") {
                    e.run = run.as_str().filter(|s| s.len() == 64 && digest(s))?.into();
                }
                if d["link_missing"] == true {
                    e.detail = "Check link unavailable".into();
                }
                "traced"
            }
            ("ohjaa", "knowledge.proposed" | "knowledge.accepted") => {
                e.topic = keys.first()?.to_string();
                e.detail = format!(
                    "{} · {} · {}",
                    key(&d["scope"])?,
                    key(&d["kind"])?,
                    key(&d["id"])?
                );
                if kind == "knowledge.accepted" {
                    "accepted"
                } else {
                    "proposed"
                }
            }
            _ => return None,
        }
        .into();
        Some(e)
    }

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
            "session.traced" => format!("Vessa linked a {agent} session to this commit"),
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
            &self.agent,
            &self.session,
            &self.commit,
            &self.tree,
            &self.run,
            &self.id,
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
            Self::Shared("SAME WORK") => format!("Same work ID · {}", e.operation),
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
    if a.repo != b.repo || a.id == b.id {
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
    None
}
