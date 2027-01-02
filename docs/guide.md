# trans LEON express / Field guide

[Back to Leon](../README.md) · [Now](#now) · [Express](#express) · [History](#history) · [Controls](#controls)

A native Linux and macOS window onto work recorded by Toimija, Sykli, Vessa and Ohjaa.
Leon reads local events, not conversations. No server or background service.
One bounded exception: the Express refresh asks `gh` once for each checked-out
branch's open pull request and `sykli status --pr` once for its standing, only
where that checkout's own Git config names a GitHub remote. At most four
checkout readers run concurrently, with results kept in checkout order. One
shared 10 s deadline covers the PR-status pass: queued work does not start after
it and late results say unknown. Every child is also individually read-only and
10 s / 1 MiB bounded, writes nothing, and says unknown where a read fails. The
Linux report command makes no network read. An event is not a proof or a
permission.

## Open

Use Git and Rust 1.98 with a [Linux desktop](../README.md#linux-setup) or
macOS with Xcode. From the root of the Leon checkout, for example:

```sh
cargo run --locked -- ../toimija ../sykli ../vessa ../ohjaa
cargo run --locked -- --check ../toimija ../sykli ../vessa ../ohjaa
```

Give Git checkout paths. Worktrees of one clone count once. With no arguments
Leon uses the JSON array of absolute paths in `checkouts.json` if present,
otherwise the current directory. Restart to change roots. `--check` reads
only event stores and needs no graphical session.

| Local files | Linux | macOS |
| --- | --- | --- |
| `checkouts.json` and optional `workspace.json` | `$XDG_CONFIG_HOME/leon` (default `~/.config/leon`) | `~/Library/Application Support/Leon` |
| `events.sqlite3` | `$XDG_STATE_HOME/leon` (default `~/.local/state/leon`) | `~/Library/Application Support/Leon` |

On Linux the native app uses Wayland when `WAYLAND_DISPLAY` is set and X11
otherwise. To use X11 instead on a system with XWayland, try
`env -u WAYLAND_DISPLAY leon .`. Both need Vulkan. The optional Linux report
is a saved snapshot, independent of the local desktop session.

## Now

**Now** opens with one row per open Toimija session in the selected
checkouts or outside repositories on this computer: agent,
task, latest step. Session markers and targeted Git metadata trigger a refresh
after a short coalescing window. Running tools are sampled every 200 ms and
applied directly to their own lines, without a full board read. Full reads use
`toimija sessions --json` in the selected checkouts and `--outside-repos` for
workspace sessions; a five-second fallback covers other working-tree changes,
abnormal process exits and missed notifications. Read-only access notifications
are ignored so Leon's own reads cannot cause a refresh loop.
It can't see unwrapped agents. An open session can be idle.
Use `toimija intent "Fix the failing login test"` inside a session to update
its task. A role, name or branch can identify the session, not the goal.

### Workspace repos

To follow additional repositories while a session is open, create the settings
folder if needed. Put an absolute directory as a JSON string, for example
`"/home/me/projects"` on Linux or `"/Users/me/projects"` on macOS, in
`workspace.json` in the settings folder above and reopen Leon without
arguments. In a Toimija session launched in that directory, use
`toimija intent "Fix the login test" --scope my-app`. **Now** follows
that direct child repo while the session is confirmed open. Name the repo
root explicitly; `.`, subpaths, symlinks and linked worktrees alone don't
select a new repo. Name a linked checkout as an additional scope to see
its Git status. Leon doesn't search the folder for other repos.

Extra repos contribute Git context and events carrying the matching
session ID. These records are live only: no SQLite history, **Open record**,
checkout-wide verdict, task breakdown command, briefing or `--check` coverage.
If a followed repo disappears, its status is partial. Closing the session
removes its extra sources on the next poll. The normal checkout list is
unchanged. Remove `workspace.json` and restart to turn this off.

### Git status

**Git** under the task shows the current repository, branch and working
tree status on this computer. If just one checkout has changes, the board
names that branch. The eight-character ID next to a branch is its current
commit. With several possible branches, open the agent to see each ID
separately. **Copy ID** copies the full hash. A new branch without a
first commit shows **No commits yet** in the details.

Open the agent for **Git now** to see staged changes,
unstaged changes and untracked files, followed by any known difference
from upstream. Conflicts and changed checkouts come first. Several
checkouts can belong to one repo. Changes are local
to the checkout; they may belong to another person or session. Even
when you pin an earlier step, Git shows the latest poll, not history.

Leon matches the launch directory and explicitly named checkout roots
against Git’s worktree list for the watched clones. It doesn’t guess
from a branch name or search unrelated directories. Git status runs once
per matched checkout per poll, without optional index locks or a fetch.
Ahead/behind compares with the locally known upstream when available;
**No file changes** describes the outer working tree, not whether anything was
pushed. Submodule commits are checked, not files inside submodules.
Leon skips status if external Git clean or process filters are configured.
Missing status is unavailable or partial. Only the summary, branch and commit ID
are kept in memory and included in copied details, never filenames or diffs.

### Stops and retries

Read the line from **Start** through the declared task to the latest step.
It shows up to four recent observations in order, not required stages or
a percentage. A failed check followed by a passing retry gets two stops.
A tick marks a pass or clean review. A cross marks results worth attention.
On the board, a coloured label marks the latest known step. In the detail
view, the black label marks the selected stop instead.
A dashed section indicates missing or omitted steps, or context rather
than a session link. An ellipsis after
the task means the line is showing only recent steps.

Click **an agent** to follow the latest step. Click **a stop** to pin it
while the line updates. The detail view lists retained observations for
the task, newest first. Select one to see its source, time and what it
means. A failed check can show a later result for the same revision in
that session. **Open record** takes you to the underlying event when
available. **Now** returns to the route.

Use ← / → to change agents, ↑ / ↓ to select stops, and Enter to follow
the latest step. Esc or **All agents** returns to the overview.

**Task** shows the agent’s declared intent and the most recent linked
results by checkout and type. Without an intent, **Context** can show
a shared goal or a linked commit subject, never a guess from a folder.
**Opened** keeps the location and declared scope.

Use **Copy board** for a plain-text summary of the agents or **Copy details**
for the selected stop, including available task outcomes for a linked check.
In History, copy the selected record or click any field in **The Record**
to copy its full value without the display line breaks. Only an explicit
copy puts text (including any local titles shown) on the system clipboard.

Leon samples development tools by process name and parent ID, never by
command arguments. If Cargo and Clippy are both visible, the stop says
**Linting Rust** and lists both tools. Cargo alone cannot distinguish
building from testing. The detail shows the neighboring observations,
not an inferred exit status.

Select a check to see its tasks, failures first. Leon asks the selected
checkout for `sykli status --run ID --json` in the background. It keeps
only task names and states in memory, not logs or commands. Missing or
mismatched reports leave the breakdown unavailable. A separate **Checkout
only** section can show the latest check for the exact files of a scoped
Git tip, including a check before commit. This is checkout context, not
the result of a sampled process or proof of the agent's work.

Only events with this session ID put checks, reviews and commit links on
its line. Sykli can name a workspace session or a linked worktree's
launch without claiming a parent. That puts the check on the agent's
line but does not create a causal edge in History. A Git tip
in a selected, explicitly scoped checkout can appear as **In scope**
without attribution to the agent. A heartbeat isn't a step. Changing
the task while Leon is watching resets its progress at the marker timestamp
(or the observation time if unavailable). A heartbeat can advance that
timestamp before the change is seen. The route lives
only in memory; reopening Leon cannot recover earlier samples or detect
when a task changed before it started watching.

**History** opens the earlier views. Use **Now** or L to return.

## Express

**Express** shows a graph. Read left to right: recent change → repository
and pull request → recorded checks and review → outcome. Select a row to
see the branch tip's subject, when available, and open individual events.
When the checked-out branch has an open pull request, the checkouts lane names
it in one line (or says unknown where a read failed), and the Express row's
detail shows where it stands toward landing — review, gate, CI, what still
blocks — read from `sykli status --pr`. Where there is no open PR, both say
nothing; a verdict appears only from a record that validated.
When a launch has a shared work ID, Express groups the tagged events first,
one row per store, newest work first. Expand a title for its full ID and
**All events**. To continue in a different session or on another laptop:

```sh
toimija run --intent "Repair login" --remember-intent -- codex
toimija run --work-id <ID> -- codex
```

Nested launches inherit the ID. It is an advisory link, not a cause, a
permission or a declaration that the goal is complete. A workspace launch
appears here once a selected store records that ID. A recorded proposal
does not establish that it still needs a decision. A check can have a
result even when the branch has no proof for that commit.

Titles are read from Toimija's local state (`TOIMIJA_STATE_DIR`, otherwise
`$XDG_STATE_HOME/toimija` or `~/.local/state/toimija`, under `.toimija/work/`).
Only IDs are indexed, never titles. A saved Linux report can show the same
ID on both machines; only the selected machine's results are displayed.
If that ID is already in the local history, its local title can label the
saved row. No copy or sync of local titles. Untagged history is not assigned an ID.

Each checkout also contributes its tip unless a work row already shows it
and covers all its local records. Extra evidence stays on the checkout row,
separate from the named task. A Git merge naming the same owner and branch
can also bring in the newest matching merge from another checkout's last three
commits. This is a shared name, not proof of shared intent or causation.

On this computer, Check and Review summarize retained events for the exact Git
tree in that checkout, including checks before commit. These are historical
results, not current approval. Mixed means outcomes differ; a cached result
alongside a pass still shows Passed. A dash means no matching record. A
branch tip with different files can appear in the detail but does not count
toward the result. A missing session link is not inferred from timing.
Linux reports never use local records.

**Done** means the change is in the locally fetched base, not that a larger
goal is complete. **Stuck** shows a reported blocker. Pending checks are
open, approvals need you, and missing evidence is unknown. Today's blockers
apply to the tip, not earlier merges. Unlinked Ohjaa proposals stay separate.
Saved Linux reports lack the original merge refs and base confirmation, so
their passing checks alone cannot produce a Done label.

### Checkouts

**Checkouts** opens the detailed track view. The snapshot uses the last three first-parent Git subjects per
checkout, local `sykli status --json` against the last fetched base, and the
machine-wide `ohjaa review --list --json` queue. Refresh to take another
snapshot. Nothing is fetched or approved. A missing tool or incomplete report
is a coverage gap, not an empty queue. Open **Show notes** or **Branches &
notes** for other local branches and warnings. The report identifies the machine observed, not the
computer on which a commit was authored.

Each track is a checkout, not a claim that separate repositories share a task.
Select it for the last three changes. A check mark is a reported pass, a
pause is a hold and a hollow circle means missing evidence. The striped
section begins at the first hold. When every checkout is at its fetched
base, revision and commit time replace the inapplicable review and approval
columns.

### Linux reports

**Open Linux report…** reads a file copied from your second laptop, not
its live state. The saved briefing shows the reported host and UTC time.
The report keeps blockers and decisions. Review and approval stops without
a recorded hold show **Not saved**, never an inferred pass.
**This PC** (Linux) or **This Mac** returns to the local reports. No automatic transfer or database
import. Timeline, Knowledge and the other tabs always describe this computer.
See [Linux instructions](../linux/README.md).

## History

Click **Events** to open a matching commit, merged branch tip or identical
file snapshot in that repository.

The left column follows retained events, newest first. **Work** shows events
with an operation or work ID, **Signals** shows recorded failures, partial checks and
reviews worth a look. These are historical observations, not live process liveness,
outstanding approvals or the current verdict on a branch.

**What happened** explains the selected outcome and lists related records
in time order with the reason for each link. Click one to follow it, or
choose **Map** to see the diagram. Local Git commit subjects (up to 240
characters) are searchable. A matched file snapshot is not a commit claim.
Solid links show a recorded parent or child. Dashed links show only a shared
commit, tree, operation, session or knowledge topic within one store, or
an explicit shared work ID, which can span stores.
A trace needs a unique run, its named check, and that check's work start.
The history cursor hides later events; it cannot recover evicted records.
Missing or ambiguous links leave the events visible with a coverage warning.

**Knowledge → Current** runs `ohjaa list` in the selected checkout when
opened or refreshed. It shows the first line of each current entry and
any warnings, even if the machine has no historical knowledge events.
This view is current regardless of the history cursor. **Event history**
shows machine-wide proposal and acceptance events at that cursor. Install
Ohjaa in `~/.cargo/bin` or on PATH for the current view.

## Controls

On Linux use **Ctrl** wherever the table shows **⌘**.

| Action | Control |
|---|---|
| Copy the board, open stop or selected record | ⌘C |
| Search a repository, ID, agent or status | ⌘K or /, then type or paste with ⌘V; Esc clears |
| Express / switch views | B / 1–4 |
| Select an event | ↑ / ↓ |
| Stop at the selection and step through timestamps | ← / →; LIVE returns to now |
| Pan / zoom / recenter | Drag or scroll / ⌘ scroll or + and − / 0 |
| Quit | ⌘Q or close the window |

## Local data

While open, Leon watches each pinned Git common directory's `false/occurrences`
and `$XDG_CONFIG_HOME/ohjaa/occurrences` (default
`~/.config/ohjaa/occurrences`) for create, modify and remove notifications.
Bursts are coalesced before a reread, and a two-second fallback rescan covers
missed notifications. Read-only access notifications are ignored. Up to 200
named JSON records per source, 64 KiB each. A store not created yet has no
retained records. Malformed files, unreadable sources and incomplete links are
reported as gaps. `--check` prints counts, with exit 4 on partial coverage, 1
on failure, 2 on usage errors, 0 otherwise.

SQLite mirrors the pinned stores in the private `events.sqlite3` in Leon's
local data folder (see [Open](#open)). This is a rebuildable index, not an archive.
It contains local names and identifiers, not transcripts, decision bodies
or raw payloads. Git titles and Ohjaa list output stay in memory only.
Local record reads send nothing. The Express PR-status exception documented
above does send the repository/branch lookup to GitHub and the PR lookup to
Sykli; the Linux report and `--check` make no network read.

Leon's contract reads, their read scope and the vendored contract pins are
registered in [contracts.md](contracts.md); the saved Linux report shape is
specified in [leon-linux.v1.md](leon-linux.v1.md).

## Build and verify

Keep `--locked` on builds. GPUI 0.2.2 pulls in xattr 0.2.3, which
uses a Linux constant removed in libc 0.2.190. Recheck Linux builds after
dependency updates.

Run `sykli run` for formatting, Clippy, tests and a linked native build.
To exercise the optional installed Sykli reader against a retained run
in this clone, use `LEON_TEST_RUN=<run-id> cargo test --locked local_task_breakdown -- --ignored`.
Use `cargo build --locked --release` for an optimized executable.
The native typefaces in `fonts/` are Geist and Geist Mono from Google Fonts,
licensed under the SIL Open Font License (both notices included).
