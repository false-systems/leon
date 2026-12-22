//! Optional local context for the window. Neither reader writes to the event index.
use crate::event::Event;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subjects(BTreeMap<String, BTreeMap<String, String>>);

impl Subjects {
    pub fn read(checkouts: &[(String, PathBuf)], events: &[Event]) -> Self {
        let mut subjects = Self::default();
        for (repo, path) in checkouts {
            let ids: BTreeSet<_> = events
                .iter()
                .filter(|e| e.repo == *repo && !e.commit.is_empty())
                .map(|e| e.commit.as_str())
                .collect();
            if ids.is_empty() {
                continue;
            }
            // IDs are full digests validated by Event::parse. Do not fetch missing
            // objects in partial clones or substitute local replacement commits.
            let Ok(out) = local("git", path)
                .args([
                    "--no-replace-objects",
                    "--no-lazy-fetch",
                    "log",
                    "--no-walk",
                    "--ignore-missing",
                    "--no-show-signature",
                    "--no-patch",
                    "--no-notes",
                    "--format=%H%x00%s",
                ])
                .args(&ids)
                .arg("--")
                .output()
            else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((hash, title)) = line.split_once('\0')
                    && ids.contains(hash)
                    && !title.trim().is_empty()
                {
                    subjects
                        .0
                        .entry(repo.clone())
                        .or_default()
                        .insert(hash.into(), title.trim().chars().take(240).collect());
                }
            }
        }
        subjects
    }

    pub fn get(&self, event: &Event) -> Option<&str> {
        self.0
            .get(&event.repo)?
            .get(&event.commit)
            .map(String::as_str)
    }
}

#[derive(Default)]
pub struct Library {
    pub checkouts: Vec<(String, PathBuf)>,
    pub index: usize,
    pub loading: bool,
    pub(crate) stale: bool,
    pub report: Option<Report>,
}

impl Library {
    pub fn invalidate(&mut self) {
        self.stale = self.loading;
        self.report = None;
    }

    pub fn finish(&mut self, index: usize, report: Report) {
        self.loading = false;
        if !self.stale && self.index == index {
            self.report = Some(report);
        }
        self.stale = false;
    }
}

pub struct Note {
    pub scope: String,
    pub kind: String,
    pub id: String,
    pub date: String,
    pub body: String,
    pub standing: Option<String>,
}

impl Note {
    pub fn matches(&self, query: &str) -> bool {
        [&self.scope, &self.kind, &self.id, &self.date, &self.body]
            .iter()
            .any(|s| s.to_lowercase().contains(query))
    }

    fn parse(line: &str) -> Option<Self> {
        let mut rest = line;
        let mut word = || {
            let (field, tail) = rest.split_once(char::is_whitespace)?;
            rest = tail.trim_start();
            Some(field.to_owned())
        };
        let scope = word()?;
        if !matches!(scope.as_str(), "mine" | "machine" | "repo") || word()? != "current" {
            return None;
        }
        let kind = word()?;
        let id = word()?;
        let date = word()?;
        chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
        if rest.is_empty() {
            return None;
        }
        Some(Self {
            scope,
            kind,
            id,
            date,
            body: rest.into(),
            standing: None,
        })
    }
}

#[derive(Default)]
pub struct Report {
    pub notes: Vec<Note>,
    pub warnings: Vec<String>,
}

// Finder does not normally inherit the shell's tool directories.
pub fn local(name: &str, path: &Path) -> Command {
    let installed = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && name != "git")
        .and_then(|home| {
            [".cargo/bin", ".local/bin"]
                .into_iter()
                .map(|dir| home.join(dir).join(name))
                .find(|p| p.is_file())
        });
    let mut cmd = Command::new(installed.unwrap_or_else(|| name.into()));
    cmd.current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    cmd
}

impl Report {
    pub fn read(path: &Path) -> Self {
        match local("ohjaa", path).arg("list").output() {
            Ok(out) => Self::parse(
                out.status.code(),
                &String::from_utf8_lossy(&out.stdout),
                &String::from_utf8_lossy(&out.stderr),
            ),
            Err(e) => Self {
                warnings: vec![format!("Could not run ohjaa list: {e}")],
                ..Self::default()
            },
        }
    }

    fn parse(code: Option<i32>, stdout: &str, stderr: &str) -> Self {
        let mut report = Self::default();
        if code != Some(0) {
            report.warnings.push(if code == Some(4) {
                "Ohjaa listed only part of the knowledge (exit 4).".into()
            } else {
                "Ohjaa could not list knowledge.".into()
            });
        }
        report.warnings.extend(stderr.lines().map(str::to_owned));
        if !matches!(code, Some(0 | 4)) {
            return report;
        }
        let mut unknown = stdout.trim().is_empty();
        for line in stdout.lines() {
            // An indented line reports whether a repository rule is in AGENTS.md.
            if line.starts_with(char::is_whitespace)
                && let Some(note) = report.notes.last_mut()
                && note.scope == "repo"
                && note.standing.is_none()
            {
                note.standing = Some(line.trim().to_owned());
                continue;
            }
            if line == "no knowledge here yet" {
                continue;
            }
            if let Some(note) = Note::parse(line) {
                report.notes.push(note);
            } else {
                unknown = true;
            }
        }
        if unknown {
            report
                .warnings
                .push("Unrecognized output from ohjaa list. Some entries may be missing.".into());
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_during_read_rejects_the_outdated_response() {
        let mut library = Library {
            loading: true,
            ..Default::default()
        };
        library.invalidate();
        library.finish(0, Report::default());
        assert!(library.report.is_none() && !library.loading);
        library.loading = true;
        library.finish(0, Report::default());
        assert!(library.report.is_some());
    }
    #[test]
    fn partial_list_keeps_current_notes_and_warnings_only() {
        let result = Report::parse(
            Some(4),
            "repo   current    decision  local-build  2026-01-02  Build locally first.\n         in AGENTS.md\nmine retired fact old 2026-01-01 unused",
            "unreadable node",
        );
        assert_eq!(result.notes.len(), 1);
        assert_eq!(result.notes[0].standing.as_deref(), Some("in AGENTS.md"));
        assert!(result.notes[0].matches("locally"));
        assert!(result.warnings.iter().any(|w| w == "unreadable node"));
        assert!(result.warnings.iter().any(|w| w.contains("exit 4")));
        assert!(result.warnings.iter().any(|w| w.contains("Unrecognized")));
        assert!(
            Report::parse(Some(0), "no knowledge here yet\n", "")
                .warnings
                .is_empty()
        );
    }
}
