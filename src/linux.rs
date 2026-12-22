//! Imported reports are display data only. No path, command or event lookup
//! ever comes from the laptop's JSON.
use crate::brief::{Brief, Change, Repo};
use serde_json::Value;
use std::io::Read;
use std::path::Path;

pub struct Laptop {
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
                merged_tip: None,
                merge_ref: None,
            });
        }
        repo.status_known &= !repo.branch.is_empty() && !repo.changes.is_empty();
        let expected = match repo.proof.as_str() {
            "proven" => None,
            "failed" => Some("checks failed"),
            "none" => Some("no proof for this commit"),
            "conflict" => Some("check results conflict"),
            "pending" => Some("checks pending"),
            _ => {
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
    Some(Laptop {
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
