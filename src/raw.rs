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
    pub work: String,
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

pub fn digest(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn key(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| token(s))
}

// Once the optional work ID is removed, only one explicit Toimija session
// can identify a parentless check. A shared goal alone never names an agent.
fn session_key<'a>(keys: &[&'a str]) -> Option<&'a str> {
    let [id] = keys else { return None };
    let (time, pid) = id.split_once('-')?;
    [time, pid]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then_some(*id)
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
        // Session/topic keys at position zero are not work identities.
        let skip = usize::from(source != "sykli");
        let (mut work, mut keys) = (String::new(), keys);
        if keys.len() > skip && keys.last().is_some_and(|s| valid_work_id(s)) {
            work = keys.pop()?.into();
        }
        if keys.iter().skip(skip).any(|s| s.starts_with("wid.")) {
            return None;
        }
        let mut e = Self {
            work,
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
                let operation = if e.parent.is_empty() {
                    session_key(&keys)
                } else {
                    e.parent
                        .strip_prefix("work-")
                        .filter(|op| keys.contains(op))
                };
                if let Some(op) = operation {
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
}

pub fn valid_work_id(id: &str) -> bool {
    id.strip_prefix("wid.").is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

use std::{
    fs,
    io::{self, Read},
    path::Path,
};

pub fn scan(
    events: &mut Vec<Event>,
    gaps: &mut Vec<String>,
    repo: &str,
    root: &Path,
    machine: bool,
) {
    let mut gap = |msg: &str| gaps.push(format!("{repo}: {msg}"));
    let mut dir = root.to_owned();
    if !machine {
        dir.push("false");
    }
    for path in [&dir, &dir.join("occurrences")] {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            _ => return gap("Cannot read event directory safely"),
        }
    }
    let Ok(entries) = fs::read_dir(dir.join("occurrences")) else {
        return gap("Cannot list events");
    };
    let mut missed = 0;
    let mut count = 0;
    for entry in entries {
        let Ok(entry) = entry else {
            missed += 1;
            continue;
        };
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        count += 1;
        if count > 200 {
            gap("More than 200 event files; read truncated");
            break;
        }
        let read = || {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let mut bytes = Vec::new();
            fs::File::open(&path)
                .ok()?
                .take(65537)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() > 65536 {
                return None;
            }
            let v = serde_json::from_slice(&bytes).ok()?;
            let e = Event::parse(repo, machine, &v)?;
            (path.file_stem()?.to_str()? == e.id).then_some(e)
        };
        match read() {
            Some(e) => events.push(e),
            None => missed += 1,
        }
    }
    if missed > 0 {
        gap(&format!("{missed} unreadable or invalid event(s)"));
    }
}
