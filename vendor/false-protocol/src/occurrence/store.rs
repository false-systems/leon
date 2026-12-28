//! Local persistence for occurrences: a current RFC 3339 timestamp and a
//! bounded write. Producers keep occurrences as files beside their work; this
//! keeps a directory within a budget and out of the clock business.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::Occurrence;

/// How many occurrences a directory keeps before the oldest is evicted.
pub const BUDGET: usize = 200;

/// The proleptic Gregorian date for days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month as u32, day as u32)
}

/// The current UTC time as an RFC 3339 string, second precision. No clock
/// crate, no allocation beyond the string.
pub fn timestamp_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let tod = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Write the occurrence as `{dir}/{id}.json`, then evict the oldest so the
/// directory holds at most [`BUDGET`] files. Idempotent — the same id writes
/// the same bytes. Errors are returned for the caller to decide whether they
/// matter; a producer that must not stop its real work treats this as a
/// warning.
pub fn save(dir: &Path, occurrence: &Occurrence) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec(occurrence).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(format!("{}.json", occurrence.id)), bytes)
        .map_err(|error| error.to_string())?;
    prune(dir);
    Ok(())
}

/// Evict the oldest files over the budget, newest kept.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let modified = entry.metadata().and_then(|m| m.modified()).ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    files.sort_by_key(|(modified, _)| *modified);
    for (_, path) in files.iter().take(files.len().saturating_sub(BUDGET)) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::occurrence::{Outcome, Severity};

    #[test]
    fn the_timestamp_is_rfc3339() {
        let stamp = timestamp_now();
        assert_eq!(stamp.len(), 20, "YYYY-MM-DDTHH:MM:SSZ: {stamp}");
        assert!(stamp.ends_with('Z'));
    }

    #[test]
    fn save_writes_and_bounds_the_directory() {
        let dir = std::env::temp_dir().join(format!(
            "false-protocol-store-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let occurrence = |id: &str| {
            Occurrence::new("producer", "work.started")
                .with_id(id)
                .with_timestamp(timestamp_now())
                .with_schema("test", "1")
                .severity(Severity::Info)
                .outcome(Outcome::Success)
                .build()
                .unwrap()
        };
        // Over the budget: the newest survive, the oldest are evicted.
        for id in 0..(BUDGET + 10) {
            save(&dir, &occurrence(&format!("occ-{id:03}"))).unwrap();
        }
        let kept = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(kept, BUDGET);
        assert!(!dir.join("occ-000.json").exists());
        assert!(dir.join(format!("occ-{:03}.json", BUDGET + 9)).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
