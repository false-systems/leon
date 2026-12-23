use super::*;

// A snapshot of a checkout, never an assertion about the agent's changes.
#[derive(Clone)]
pub(super) struct Checkout {
    repo: String,
    status: Option<Status>,
}

#[derive(Clone)]
struct Status {
    branch: String,
    changes: Vec<&'static str>,
    tracking: String,
}

impl Status {
    fn read(dir: &Path, common: &Path) -> Option<Self> {
        // A registered worktree can have disappeared or been replaced.
        let dot = dir.join(".git");
        if !dir.is_absolute() || dir.canonicalize().ok()? != dir || dot.canonicalize().ok()? != dot
        {
            return None;
        }
        let identity = crate::local::local("git", dir)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "--show-toplevel",
            ])
            .output()
            .ok()?;
        identity.status.success().then_some(())?;
        let mut paths = std::str::from_utf8(&identity.stdout)
            .ok()?
            .lines()
            .map(Path::new);
        let admin = paths.next()?.canonicalize().ok()?;
        if paths.next()?.canonicalize().ok()? != common
            || paths.next()? != dir
            || paths.next().is_some()
        {
            return None;
        }
        if admin == common {
            (dot == common).then_some(())?;
        } else {
            // Check the reverse link too: another index in this clone is not ours.
            (admin.parent()? == common.join("worktrees")).then_some(())?;
            let back = std::fs::read_to_string(admin.join("gitdir")).ok()?;
            (admin
                .join(back.trim_end_matches(['\r', '\n']))
                .canonicalize()
                .ok()?
                == dot)
                .then_some(())?;
        }
        // Even a read-only status can start an external clean filter. Don't
        // disable it and misreport changes: leave the working state unknown.
        let filters = crate::local::local("git", dir)
            .args([
                "config",
                "--name-only",
                "--get-regexp",
                r"^filter\..*\.(process|clean)$",
            ])
            .output()
            .ok()?;
        (filters.status.code() == Some(1)
            && filters.stderr.is_empty()
            && filters.stdout.is_empty())
        .then_some(())?;
        let out = crate::local::local("git", dir)
            .env_remove("GIT_INDEX_FILE")
            .args([
                "--no-optional-locks",
                "--no-lazy-fetch",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.quotePath=true",
                "status",
                "--porcelain=v2",
                "--branch",
                "--ahead-behind",
                "--untracked-files=normal",
                "--ignore-submodules=dirty",
            ])
            .output()
            .ok()?;
        (out.status.success() && out.stderr.is_empty()).then_some(())?;
        Self::parse(std::str::from_utf8(&out.stdout).ok()?)
    }

    // Non-z porcelain quotes embedded newlines. Never retain the path fields.
    fn parse(output: &str) -> Option<Self> {
        let mut branch = None;
        let mut oid = None;
        let mut tracking = String::new();
        let (mut conflict, mut staged, mut modified, mut untracked) = (false, false, false, false);
        for line in output.lines() {
            if let Some(head) = line.strip_prefix("# branch.head ") {
                branch = Some(head);
            } else if let Some(hash) = line.strip_prefix("# branch.oid ") {
                oid = Some(hash);
            } else if line.starts_with("# branch.upstream ") {
                tracking = "tracking unknown".into();
            } else if let Some(ab) = line.strip_prefix("# branch.ab +") {
                let (ahead, behind) = ab.split_once(" -")?;
                let (ahead, behind) = (ahead.parse::<usize>().ok()?, behind.parse::<usize>().ok()?);
                tracking = match (ahead, behind) {
                    (0, 0) => String::new(),
                    (a, 0) => format!("{a} ahead"),
                    (0, b) => format!("{b} behind"),
                    (a, b) => format!("{a} ahead · {b} behind"),
                };
            } else {
                match line.as_bytes() {
                    [b'1' | b'2', b' ', x, y, b' ', ..] => {
                        staged |= *x != b'.';
                        modified |= *y != b'.';
                    }
                    [b'u', b' ', ..] => conflict = true,
                    [b'?', b' ', ..] => untracked = true,
                    [b'#', b' ', ..] => (),
                    _ => return None,
                }
            }
        }
        let branch = match (branch?, oid?) {
            ("(detached)", hash) => format!("detached {}", crate::event::short(hash)),
            (name, "(initial)") => format!("{name} (unborn)"),
            (name, _) => name.into(),
        };
        let changes = [
            (conflict, "conflicts"),
            (staged, "staged"),
            (modified, "modified"),
            (untracked, "untracked"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        Some(Self {
            branch,
            changes,
            tracking,
        })
    }
}

impl Checkout {
    pub(super) fn read(repo: &str, dir: &Path, common: &Path) -> Self {
        Self {
            repo: repo.into(),
            status: Status::read(dir, common),
        }
    }
    pub(super) fn description(&self) -> String {
        let Some(s) = &self.status else {
            return format!("{} · Git unavailable", self.repo);
        };
        let mut text = format!(
            "{} / {} · {}",
            self.repo,
            s.branch,
            if s.changes.is_empty() {
                "clean".into()
            } else {
                s.changes.join(", ")
            }
        );
        if !s.tracking.is_empty() {
            text.push_str(" · ");
            text.push_str(&s.tracking);
        }
        text
    }
}

// Keep the state visible even when the branch needs to be elided.
fn summary(checkouts: &[Checkout], mut partial: bool) -> (String, String) {
    match checkouts {
        [] if partial => ("Checkout list incomplete".into(), "partial".into()),
        [] => ("No watched checkout matched".into(), String::new()),
        [one] if !partial => {
            let Some(status) = &one.status else {
                return (one.repo.clone(), "unavailable".into());
            };
            let mut state = match status.changes.as_slice() {
                [] => "clean".to_owned(),
                ["conflicts", ..] => "conflicts".into(),
                [only] => only.to_string(),
                [a, b] => format!("{a} + {b}"),
                _ => "changes".into(),
            };
            if !status.tracking.is_empty() {
                state.push_str(" · ");
                state.push_str(&status.tracking);
            }
            (format!("{} / {}", one.repo, status.branch), state)
        }
        many => {
            let names = many
                .iter()
                .map(|c| c.repo.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let mut changed = 0;
            let mut conflict = false;
            for g in many {
                if let Some(s) = &g.status {
                    changed += usize::from(!s.changes.is_empty());
                    conflict |= s.changes.contains(&"conflicts");
                } else {
                    partial = true;
                }
            }
            let state = match (partial, conflict) {
                (true, true) => "conflicts · partial".into(),
                (true, false) => "partial".into(),
                (false, true) => "conflicts".into(),
                (false, false) if changed == 0 => format!("{} checkouts · clean", many.len()),
                _ => format!("{changed} of {} changed", many.len()),
            };
            (names, state)
        }
    }
}

pub(super) fn strip(w: &Worker) -> Div {
    let (repo, state) = summary(&w.git, w.git_partial);
    row()
        .gap_2()
        .child(label("GIT", PAPER).px_1().bg(rgb(INK)).flex_none())
        .child(label(repo, INK).text_size(px(12.)).truncate().min_w_0())
        .when(!state.is_empty(), |r| {
            r.child(
                label(
                    format!("· {state}"),
                    if state.contains("clean") { MUTED } else { RUST },
                )
                .text_size(px(12.))
                .flex_none(),
            )
        })
}

pub(super) fn panel(w: &Worker) -> Option<Div> {
    (!w.git.is_empty() || w.git_partial).then(|| {
        col()
            .mt_3()
            .pt_2()
            .flex_none()
            .gap_1()
            .border_t_1()
            .border_color(rgb(INK))
            .child(label("GIT NOW  /  WATCHED CHECKOUTS IN SCOPE", MUTED))
            .when(w.git_partial, |s| {
                s.child(label("Partial · not all checkouts could be read", RUST))
            })
            .children(
                w.git
                    .iter()
                    .map(|g| label(g.description(), INK).text_size(px(13.))),
            )
    })
}

#[cfg(test)]
mod tests {
    use super::{Board, Checkout, Status, summary};
    use serde_json::json;
    use std::fs;
    use std::path::Path;

    #[test]
    fn conflicts_survive_partial_coverage_and_no_upstream_is_not_a_pass() {
        let report = "# branch.oid abcdef012345\n# branch.head fix\n# branch.upstream origin/fix\n# branch.ab +3 -2\nu UU N... 1 1 1 1 x x x name\n";
        let g = Checkout {
            repo: "demo".into(),
            status: Status::parse(report),
        };
        assert_eq!(
            g.description(),
            "demo / fix · conflicts · 3 ahead · 2 behind"
        );
        let unknown = Checkout {
            repo: "other".into(),
            status: None,
        };
        assert_eq!(summary(&[g, unknown], false).1, "conflicts · partial");
        assert!(Status::parse("# branch.head main\n").is_none());
        assert!(Status::parse("# branch.oid abcdef012345\n# branch.head main\n?\n").is_none());
        let detached =
            Status::parse("# branch.oid abcdef012345\n# branch.head (detached)\n").unwrap();
        assert_eq!(detached.branch, "detached abcdef01");
        assert!(detached.tracking.is_empty());
    }

    #[test]
    fn status_belongs_to_the_linked_checkout_not_the_main_branch() {
        // Exercise the real polling code without inheriting e.g. global LFS
        // filters or a hook's index. Never change the parallel tests' env.
        if std::env::var_os("GIT_CONFIG_GLOBAL").as_deref()
            != Some(std::ffi::OsStr::new("/dev/null"))
            || std::env::var_os("GIT_CONFIG_NOSYSTEM").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            let name =
                "ui::live::git::tests::status_belongs_to_the_linked_checkout_not_the_main_branch";
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("TMPDIR", std::env::temp_dir())
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["--exact", name])
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && report.contains("1 passed"),
                "{report}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "leon-status-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let main = dir.join("demo");
        let linked = dir.join("other checkout");
        fs::create_dir(&main).unwrap();
        let git = |path: &Path, args: &[&str]| {
            let result = crate::tests::fixture_git(path)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{:?}", result.stderr);
        };
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["commit", "--allow-empty", "-qm", "Start"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-qb",
                "fix/ticket",
                linked.to_str().unwrap(),
            ],
        );
        fs::write(linked.join("one"), "first").unwrap();
        git(&linked, &["add", "one"]);
        fs::write(linked.join("one"), "edited").unwrap();
        fs::write(linked.join("private\nfile"), "").unwrap();
        let mut b = Board::default();
        let mut a = super::super::tests::session("a", 10);
        a["worktree"] = json!(linked);
        a["scope"] = json!([]);
        let mut workspace = super::super::tests::session("b", 20);
        workspace["worktree"] = json!(dir);
        workspace["scope"] = json!(["demo", "other checkout", "not a repo"]);
        b.ingest(
            "demo",
            &json!({"coverage":{"status":"available"},"sessions":[a,workspace]}),
            false,
        );
        b.scoped_tips("demo", &main).unwrap();
        assert_eq!(b.rows["a"].git.len(), 1);
        let desc = b.rows["a"].git[0].description();
        for expected in ["demo", "fix/ticket", "staged", "modified", "untracked"] {
            assert!(desc.contains(expected), "{desc}");
        }
        assert!(!desc.contains("private"));
        assert!(b.rows["a"].nearby.is_none());
        assert_eq!(summary(&b.rows["a"].git, true).1, "partial");
        assert_eq!(b.rows["b"].git.len(), 2);
        assert_eq!(summary(&b.rows["b"].git, false).1, "1 of 2 changed");
        assert!(
            b.rows["b"]
                .git
                .iter()
                .any(|g| g.description().contains("main · clean"))
        );
        let common = crate::local::git_dir(&main).unwrap();
        git(&linked, &["config", "filter.example.clean", "cat"]);
        let filtered = Status::read(&linked, &common);
        git(&linked, &["config", "--unset", "filter.example.clean"]);
        let other = dir.join("other");
        git(
            &main,
            &["worktree", "add", "--detach", other.to_str().unwrap()],
        );
        fs::copy(other.join(".git"), linked.join(".git")).unwrap();
        let replaced = Status::read(&linked, &common);
        fs::remove_dir_all(dir).unwrap();
        assert!(
            filtered.is_none() && replaced.is_none(),
            "filter skipped: {}, stale registration skipped: {}",
            filtered.is_none(),
            replaced.is_none()
        );
    }
}
