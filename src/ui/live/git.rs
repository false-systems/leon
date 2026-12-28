use super::*;
use crate::local::BoundedOutput;

pub(super) const PARTIAL: &str = "Partial Git status · not all checkouts could be read";

// A snapshot of a checkout, never an assertion about the agent's changes.
#[derive(Clone)]
pub(super) struct Checkout {
    repo: String,
    status: Option<Status>,
}

#[derive(Clone)]
struct Status {
    branch: String,
    commit: Option<String>,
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
            .output_bounded()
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
            .output_bounded()
            .ok()?;
        (filters.status.code() == Some(1)
            && filters.stderr.is_empty()
            && filters.stdout.is_empty())
        .then_some(())?;
        let out = crate::local::local("git", dir)
            .env_remove("GIT_INDEX_FILE")
            .args([
                "--no-optional-locks",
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
            .output_bounded()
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
                tracking = [(ahead, "ahead"), (behind, "behind")]
                    .into_iter()
                    .filter(|(count, _)| *count != 0)
                    .map(|(count, way)| {
                        format!(
                            "{count} {} {way}",
                            if count == 1 { "commit" } else { "commits" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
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
        let branch = branch?;
        let commit = match oid? {
            "(initial)" if branch != "(detached)" => None,
            hash if crate::raw::digest(hash) && hash.bytes().any(|b| b != b'0') => {
                Some(hash.to_owned())
            }
            _ => return None,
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
            branch: if branch == "(detached)" {
                "detached".into()
            } else {
                branch.to_owned()
            },
            commit,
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
    fn location(&self) -> String {
        match &self.status {
            Some(s) => format!("{} / {}", self.repo, s.branch),
            None => self.repo.clone(),
        }
    }

    fn commit(&self) -> Option<&str> {
        self.status.as_ref()?.commit.as_deref()
    }

    fn state(&self) -> State {
        match self.status.as_ref().map(|s| s.changes.as_slice()) {
            None => State::Unknown,
            Some([]) => State::Clean,
            Some(["conflicts", ..]) => State::Conflict,
            Some(_) => State::Changed,
        }
    }

    fn explanation(&self) -> String {
        let Some(s) = &self.status else {
            return "Git status unavailable".into();
        };
        let mut parts: Vec<String> = s
            .changes
            .iter()
            .map(|change| {
                match *change {
                    "conflicts" => "Unresolved conflicts",
                    "staged" => "Staged for commit",
                    "modified" => "Unstaged changes",
                    "untracked" => "Untracked files",
                    other => other,
                }
                .to_owned()
            })
            .collect();
        if parts.is_empty() {
            parts.push("No file changes".into());
        }
        if !s.tracking.is_empty() {
            parts.push(if s.tracking == "tracking unknown" {
                "Upstream comparison unavailable".into()
            } else {
                format!("Compared with upstream: {}", s.tracking)
            });
        }
        parts.join(" · ")
    }

    pub(super) fn description(&self) -> String {
        let mut text = format!("{} · {}", self.location(), self.explanation());
        if let Some(s) = &self.status {
            text.push_str(" · ");
            text.push_str(s.commit.as_deref().unwrap_or("No commits yet"));
        }
        text
    }
}

// Order by what needs attention, keeping the original order within each group.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Conflict,
    Changed,
    Unknown,
    Clean,
}

pub(super) fn ordered(checkouts: &[Checkout]) -> Vec<&Checkout> {
    let mut list: Vec<_> = checkouts.iter().collect();
    list.sort_by_key(|c| c.state());
    list
}

fn summary(checkouts: &[Checkout], partial: bool) -> (String, String, Option<&str>) {
    let list = ordered(checkouts);
    let Some(first) = list.first() else {
        return (
            if partial {
                "Repo list incomplete"
            } else {
                "No matching repo in Leon"
            }
            .into(),
            String::new(),
            None,
        );
    };
    let conflict = first.state() == State::Conflict;
    let changed = list
        .iter()
        .take_while(|c| c.state() <= State::Changed)
        .count();
    let incomplete = partial || list.iter().any(|c| c.state() == State::Unknown);
    let single = list.len() == 1 || changed == 1;
    let location = if single {
        first.location()
    } else {
        let relevant = if changed > 0 {
            &list[..changed]
        } else {
            &list[..]
        };
        relevant
            .iter()
            .map(|c| c.repo.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let state = match (conflict, incomplete, changed) {
        (true, true, _) => "Conflicts · partial status".into(),
        (true, false, _) => "Unresolved conflicts".into(),
        (_, true, _) if list.len() == 1 && !partial => "Status unavailable".into(),
        (_, true, 0) => "Partial status".into(),
        (_, true, _) => "Changes · partial status".into(),
        (_, _, 0) if list.len() > 1 => format!("{} checkouts · No file changes", list.len()),
        (_, _, 0) => "No file changes".into(),
        (_, _, _) if list.len() == 1 => "Uncommitted changes".into(),
        _ => format!("{changed} of {} checkouts changed", list.len()),
    };
    (location, state, if single { first.commit() } else { None })
}

pub(super) fn strip(w: &Worker) -> Div {
    let (mut location, state, commit) = summary(&w.git, w.git_partial);
    if w.no_repo_declared() && !w.git_partial {
        location = "No repo declared".into();
    }
    let clean = !w.git_partial && w.git.iter().all(|c| c.state() == State::Clean);
    row()
        .gap(px(6.))
        .min_w_0()
        .child(label("GIT", PAPER).px_1().bg(rgb(INK)).flex_none())
        .child(
            label(location, INK)
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(12.))
                .truncate()
                .min_w_0(),
        )
        .when_some(commit, |r, hash| {
            r.child(
                label(crate::event::short(hash).to_owned(), INK)
                    .px_1()
                    .bg(rgb(OCHRE))
                    .flex_none(),
            )
        })
        .when(!state.is_empty(), |r| {
            r.child(
                row()
                    .gap_2()
                    .flex_none()
                    .child(div().w(px(1.)).h(px(14.)).bg(rgb(RULE)))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if clean { MUTED } else { RUST }))
                            .child(state),
                    ),
            )
        })
}

fn commit_button(g: &Checkout, i: usize, cx: &mut Context<Leon>) -> Option<Div> {
    let s = g.status.as_ref()?;
    let Some(hash) = &s.commit else {
        return Some(label("No commits yet", MUTED));
    };
    let full = hash.clone();
    Some(
        div().flex_none().child(
            row()
                .id(("copy-commit", i))
                .cursor_pointer()
                .px_2()
                .h(px(26.))
                .gap_2()
                .bg(rgb(OCHRE))
                .hover(|s| s.bg(rgb(RULE)))
                .child(label(crate::event::short(hash).to_owned(), INK).text_size(px(13.)))
                .child(label("COPY ID", INK))
                .on_click(cx.listener(move |v, _, _, cx| v.write_copy(full.clone(), cx))),
        ),
    )
}

pub(super) fn panel(w: &Worker, cx: &mut Context<Leon>) -> Option<Div> {
    (!w.git.is_empty() || w.git_partial).then(|| {
        col()
            .mt_3()
            .pt_2()
            .flex_none()
            .gap_2()
            .border_t_1()
            .border_color(rgb(INK))
            .child(label(format!("GIT NOW  /  ON {LOCAL}"), MUTED))
            .when(w.git_partial, |s| s.child(label(PARTIAL, RUST)))
            .children(ordered(&w.git).into_iter().enumerate().map(|(i, g)| {
                let ink = if g.state() == State::Clean {
                    MUTED
                } else {
                    RUST
                };
                row()
                    .items_start()
                    .gap_3()
                    .child(div().w(px(6.)).h(px(19.)).bg(rgb(ink)).flex_none())
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .gap_3()
                                    .child(title(g.location()).min_w_0())
                                    .children(commit_button(g, i, cx)),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(ink))
                                    .child(g.explanation()),
                            ),
                    )
            }))
    })
}

#[cfg(test)]
mod tests {
    use super::{Board, Checkout, Status, summary};
    use serde_json::json;
    use std::fs;
    use std::path::Path;

    #[test]
    fn copy_the_full_current_commit_and_never_invent_one() {
        let hash = "b8f12039".repeat(5);
        let report = format!(
            "# branch.oid {hash}\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +1 -2\n"
        );
        let g = Checkout {
            repo: "demo".into(),
            status: Status::parse(&report),
        };
        let copy = g.description();
        assert!(copy.contains(&hash), "{copy}");
        assert!(copy.contains("1 commit ahead") && copy.contains("2 commits behind"));
        let empty = Checkout {
            repo: "demo".into(),
            status: Status::parse("# branch.oid (initial)\n# branch.head main\n"),
        };
        assert!(empty.description().contains("No commits yet"));
        assert!(Status::parse("# branch.oid not-a-commit\n# branch.head main\n").is_none());
    }

    #[test]
    fn lead_with_the_changed_branch_not_the_first_checkout() {
        let checkout = |branch: &str, changes| Checkout {
            repo: "demo".into(),
            status: Some(Status {
                branch: branch.into(),
                commit: Some(if branch == "main" {
                    "1".repeat(40)
                } else {
                    "2".repeat(40)
                }),
                changes,
                tracking: "2 commits ahead".into(),
            }),
        };
        let rows = [
            checkout("main", vec![]),
            checkout("fix/profile", vec!["staged", "modified"]),
        ];
        assert_eq!(summary(&rows, false).0, "demo / fix/profile");
        assert_eq!(summary(&rows[..1], false).1, "No file changes");
        let clean = [rows[0].clone(), checkout("fix/profile", vec![])];
        assert_eq!(summary(&clean, false).1, "2 checkouts · No file changes");
        assert_eq!(summary(&rows[..1], true).1, "Partial status");
        assert_eq!(summary(&rows, true).1, "Changes · partial status");
        assert_eq!(summary(&rows[1..], false).1, "Uncommitted changes");
        assert!(rows[0].description().contains("2 commits ahead"));
        assert_eq!(summary(&rows, false).2, rows[1].commit());
        assert!(summary(&clean, false).2.is_none());
    }

    #[test]
    fn conflicts_survive_partial_coverage_and_no_upstream_is_not_a_pass() {
        let report = "# branch.oid abcdef0123456789abcdef0123456789abcdef01\n# branch.head fix\n# branch.upstream origin/fix\n# branch.ab +3 -2\nu UU N... 1 1 1 1 x x x name\n";
        let g = Checkout {
            repo: "demo".into(),
            status: Status::parse(report),
        };
        assert_eq!(
            g.description(),
            "demo / fix · Unresolved conflicts · Compared with upstream: 3 commits ahead · 2 commits behind · abcdef0123456789abcdef0123456789abcdef01"
        );
        let unknown = Checkout {
            repo: "other".into(),
            status: None,
        };
        assert_eq!(
            summary(&[g, unknown], false).1,
            "Conflicts · partial status"
        );
        assert!(Status::parse("# branch.head main\n").is_none());
        assert!(
            Status::parse(
                "# branch.oid abcdef0123456789abcdef0123456789abcdef01\n# branch.head main\n?\n"
            )
            .is_none()
        );
        let detached = Status::parse(
            "# branch.oid abcdef0123456789abcdef0123456789abcdef01\n# branch.head (detached)\n",
        )
        .unwrap();
        assert_eq!(detached.branch, "detached");
        assert_eq!(
            detached.commit.as_deref().map(crate::event::short),
            Some("abcdef01")
        );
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
        git(
            &linked,
            &["commit", "--allow-empty", "-qm", "Linked checkout only"],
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
        b.scoped_tips("demo", &main, false).unwrap();
        assert_eq!(b.rows["a"].git.len(), 1);
        let head = crate::tests::fixture_git(&linked)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(head.status.success());
        assert_eq!(
            b.rows["a"].git[0].commit(),
            Some(std::str::from_utf8(&head.stdout).unwrap().trim())
        );
        let desc = b.rows["a"].git[0].description();
        for expected in [
            "demo",
            "fix/ticket",
            "Staged for commit",
            "Unstaged changes",
            "Untracked files",
        ] {
            assert!(desc.contains(expected), "{desc}");
        }
        assert!(!desc.contains("private"));
        assert!(b.rows["a"].nearby.is_none());
        assert_eq!(
            summary(&b.rows["a"].git, true).1,
            "Changes · partial status"
        );
        assert_eq!(b.rows["b"].git.len(), 2);
        assert_eq!(
            summary(&b.rows["b"].git, false).1,
            "1 of 2 checkouts changed"
        );
        assert!(
            b.rows["b"]
                .git
                .iter()
                .any(|g| g.description().contains("main · No file changes"))
        );
        let common = crate::local::git_dir(&main).unwrap();
        let mut follow = Board::default();
        follow.ingest(
            "Workspace",
            &json!({"coverage":{"status":"available"},"sessions":[workspace]}),
            false,
        );
        follow.follow(&dir, &[]);
        assert_eq!(follow.rows["b"].git.len(), 2);
        assert!(follow.gaps.is_empty(), "{:?}", follow.gaps);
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
