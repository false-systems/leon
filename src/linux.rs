//! Imported reports are display data only. No path, command or event lookup
//! ever comes from the laptop's JSON.
use crate::brief::{Brief, Change, Repo, proof_reason};
use serde_json::Value;
use std::io::Read;
use std::path::Path;

pub struct Laptop {
    pub work: Vec<crate::raw::Event>,
    pub host: String,
    pub data: Brief,
}

pub fn read(path: &Path) -> Result<Laptop, String> {
    const LIMIT: u64 = 1024 * 1024;
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("Choose a regular Leon report up to 1 MiB.".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("Report exceeds 1 MiB.".into());
    }
    parse(&serde_json::from_slice(&bytes).map_err(|_| "Invalid report JSON.")?)
        .ok_or_else(|| "Incomplete or unsupported Leon Linux report.".into())
}

fn parse(v: &Value) -> Option<Laptop> {
    if v["schema"] != "leon-linux.v1" {
        return None;
    }
    let host = v["host"].as_str()?;
    if host.is_empty() || host.len() > 255 || host.chars().any(char::is_control) {
        return None;
    }
    let stamp = v["stamp"].as_str()?;
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d  %H:%M:%S UTC").ok()?;
    let mut data = Brief {
        stamp: stamp.into(),
        decisions: serde_json::from_value(v["decisions"].clone()).ok()?,
        blocked: serde_json::from_value(v["blocked"].clone()).ok()?,
        other: serde_json::from_value(v["other"].clone()).ok()?,
        warnings: serde_json::from_value(v["warnings"].clone()).ok()?,
        repos: vec![],
    };
    for r in v["repos"].as_array()? {
        let mut repo = Repo {
            name: r["name"].as_str()?.into(),
            branch: r["branch"].as_str()?.into(),
            proof: r["proof"].as_str()?.into(),
            status_known: r["status_known"].as_bool()?,
            ..Default::default()
        };
        for c in r["changes"].as_array()? {
            repo.changes.push(Change {
                tree: String::new(),
                stamp: c["stamp"].as_str()?.into(),
                id: c["id"].as_str()?.into(),
                subject: c["subject"].as_str()?.into(),
                merged_tip: match &c["merged_tip"] {
                    Value::Null => None,
                    Value::String(tip) if crate::raw::digest(tip) => Some(tip.clone()),
                    _ => return None,
                },
                merge_ref: None,
            });
        }
        repo.status_known &= !repo.branch.is_empty() && !repo.changes.is_empty();
        let expected = match proof_reason(&repo.proof) {
            Some(reason) => reason,
            None => {
                repo.status_known = false;
                None
            }
        };
        if let Some(reason) = expected {
            let prefix = format!("{} / {}: ", repo.name, repo.branch);
            if !data.blocked.iter().any(|b| {
                b.strip_prefix(&prefix)
                    .is_some_and(|s| s.split(" · ").any(|item| item == reason))
            }) {
                repo.status_known = false;
                data.blocked.push(format!("{prefix}{reason}"));
            }
        }
        data.repos.push(repo);
    }
    if data.repos.is_empty() {
        return None;
    }
    if data.warnings.is_empty() && data.repos.iter().any(|r| !r.status_known) {
        data.warnings
            .push("The saved report has incomplete checkout information.".into());
    }
    let mut work = vec![];
    if let Some(rows) = v.get("work") {
        for row in rows.as_array()? {
            let field = |key: &str| row[key].as_str();
            let id = field("work")?;
            let repo = field("repo")?;
            let kind = field("kind")?;
            let status = field("status")?;
            let commit = field("commit")?;
            let tree = field("tree")?;
            if !crate::raw::valid_work_id(id)
                || !(repo == "Ohjaa home" || data.repos.iter().any(|r| r.name == repo))
                || ![commit, tree]
                    .into_iter()
                    .all(|s| s.is_empty() || crate::raw::digest(s))
            {
                return None;
            }
            match (kind, status, repo == "Ohjaa home") {
                (
                    "check.finished",
                    "passed" | "failed" | "blocked" | "partial" | "errored" | "cached",
                    false,
                ) if !tree.is_empty() => (),
                ("review.verdict", "fine" | "look" | "blocking", false)
                    if !tree.is_empty() && !commit.is_empty() => {}
                ("session.traced", "traced", false) | ("land.merged", "merged", false)
                    if !commit.is_empty() => {}
                ("work.started", "started", false)
                | ("knowledge.proposed", "proposed", true)
                | ("knowledge.accepted", "accepted", true) => (),
                _ => return None,
            }
            work.push(crate::raw::Event {
                work: id.into(),
                repo: repo.into(),
                kind: kind.into(),
                status: status.into(),
                commit: commit.into(),
                tree: tree.into(),
                at: field("at")?.parse().ok()?,
                ..Default::default()
            });
        }
        work.sort_by_key(|e| std::cmp::Reverse(e.at));
    }
    Some(Laptop {
        work,
        host: host.to_owned(),
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn another_checkout_cannot_supply_a_missing_blocker() {
        let repos: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|name| {
                serde_json::json!({
                    "name":name,"branch":"main","proof":"failed","status_known":true,
                    "changes":[{"id":"abc","stamp":"22 Dec","subject":"demo"}]
                })
            })
            .collect();
        let report=parse(&serde_json::json!({"schema":"leon-linux.v1","host":"second","stamp":"2026-12-22  12:45:00 UTC",
          "decisions":[],"blocked":["one / main: checks failed"],"other":[],"warnings":[],"repos":repos})).unwrap();
        assert!(report.data.repos[0].status_known);
        assert!(!report.data.repos[1].status_known);
        assert!(!report.data.warnings.is_empty());
        assert!(
            report
                .data
                .blocked
                .iter()
                .any(|b| b.starts_with("two / main: "))
        );
    }

    #[test]
    fn partial_and_stale_saved_proof_reasons_remain_known() {
        for (proof, reason) in [("partial", "partial proof"), ("stale", "proof stale")] {
            let blocked = format!("demo / main: {reason}");
            let report = parse(&serde_json::json!({
                "schema":"leon-linux.v1","host":"second","stamp":"2026-12-22  12:45:00 UTC",
                "decisions":[],"blocked":[blocked],"other":[],"warnings":[],
                "repos":[{"name":"demo","branch":"main","proof":proof,"status_known":true,
                  "changes":[{"id":"abc","stamp":"22 Dec","subject":"demo"}]}]
            }))
            .unwrap();
            assert!(report.data.repos[0].status_known, "{proof}");
            assert!(report.data.warnings.is_empty(), "{proof}");
            assert_eq!(report.data.blocked, [format!("demo / main: {reason}")]);
        }
    }

    #[test]
    fn saved_work_is_scoped_to_the_reporting_machine() {
        let mut v = serde_json::json!({"schema":"leon-linux.v1","host":"second","stamp":"2026-12-22  12:45:00 UTC",
          "decisions":[],"blocked":[],"other":[],"warnings":["partial"],
          "repos":[{"name":"demo","branch":"main","proof":"unknown","status_known":false,"changes":[]}],
          "work":[{"repo":"demo","work":"wid.0123456789abcdef0123456789abcdef","kind":"check.finished","status":"passed","at":"2026-12-22T11:00:00Z","tree":"a".repeat(40),"commit":""}]});
        let report = parse(&v).unwrap();
        assert_eq!(report.work.len(), 1);
        let mut landed = v.clone();
        let tip = "a".repeat(40);
        landed["repos"][0]["changes"] =
            serde_json::json!([{"id":"merge","stamp":"now","subject":"title","merged_tip":tip}]);
        let c = parse(&landed).unwrap();
        assert_eq!(c.data.repos[0].changes[0].merged_tip.as_ref(), Some(&tip));
        landed["work"][0]["kind"] = "land.merged".into();
        landed["work"][0]["status"] = "merged".into();
        landed["work"][0]["commit"] = tip.into();
        assert!(parse(&landed).is_some());
        assert_eq!(report.work[0].work, "wid.0123456789abcdef0123456789abcdef");
        v["work"][0]["repo"] = "elsewhere".into();
        assert!(parse(&v).is_none());
        v["work"][0]["repo"] = "demo".into();
        v["work"][0]["work"] = "../not-work".into();
        assert!(parse(&v).is_none());
    }

    #[test]
    fn report_cannot_silently_drop_missing_coverage() {
        let mut v = serde_json::json!({"schema":"leon-linux.v1","host":"second","stamp":"2026-12-22  12:45:00 UTC",
          "decisions":[["demo","review me"]],"blocked":[],"other":[],
          "repos":[{"name":"demo","branch":"main","proof":"unknown","status_known":false,"changes":[]}]});
        assert!(parse(&v).is_none());
        v["warnings"] = serde_json::json!(["tool unavailable"]);
        let report = parse(&v).unwrap();
        assert_eq!(report.data.warnings.len(), 1);
        assert_eq!(report.data.decisions[0].1, "review me");
        v["warnings"] = serde_json::json!([]);
        assert!(!parse(&v).unwrap().data.warnings.is_empty());
        v["repos"][0]["status_known"] = serde_json::json!(true);
        assert!(!parse(&v).unwrap().data.repos[0].status_known);
        v["stamp"] = serde_json::json!("now");
        assert!(parse(&v).is_none());
    }
}
