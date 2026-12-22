# Leon

A native macOS window onto work recorded by Toimija, Sykli, Vessa and Ohjaa.
Leon reads local events, not conversations. No network, server or background
service. An event is not a proof or a permission.

## Open

Use macOS with Git, Xcode and Rust 1.98. From this checkout:

```sh
cargo run --locked -- ../toimija ../sykli ../vessa ../ohjaa
cargo run --locked -- --check ../toimija ../sykli ../vessa ../ohjaa
```

Give Git checkout paths. Worktrees of one clone count once. With no arguments
Leon uses the JSON array of absolute paths in
`~/Library/Application Support/Leon/checkouts.json` if present, otherwise the
current directory. Restart to change roots. The four tools are not invoked.
An installed Leon.app opens the same view from Finder.

## Read the work

The left column follows retained events, newest first. **Work** shows events
with an operation ID, **Signals** shows recorded failures, partial checks and
reviews worth a look, and **Knowledge** shows machine-wide proposals and
acceptances. These are historical observations, not live process liveness,
outstanding approvals or the current verdict on a branch.

Select an event. Click another node or an inspector link to follow it.
Solid links show a recorded parent or child. Dashed links show only a shared
commit, tree, operation, session or knowledge topic within one store.
A trace needs a unique run, its named check, and that check's work start.
The history cursor hides later events; it cannot recover evicted records.
Missing or ambiguous links leave the events visible with a coverage warning.

| Action | Control |
|---|---|
| Search a repository, ID, agent or status | ⌘K or /, then type; Esc clears |
| Switch views | 1–4 |
| Select an event | ↑ / ↓ |
| Stop at the selection and step through timestamps | ← / →; LIVE returns to now |
| Pan / zoom / recenter | Drag or scroll / ⌘ scroll or + and − / 0 |
| Quit | ⌘Q or close the window |

## Local data

While open, Leon reads each Git common directory's `false/occurrences` and
`$XDG_CONFIG_HOME/ohjaa/occurrences` (default `~/.config/ohjaa/occurrences`)
every two seconds. Up to 200 named JSON records per source, 64 KiB each.
A store not created yet has no retained records. Malformed files, unreadable
sources and incomplete links are reported as gaps. `--check` prints counts,
with exit 4 on partial coverage, 1 on failure, 2 on usage errors, 0 otherwise.

SQLite mirrors the selected stores in the private `events.sqlite3` in Leon's
Application Support folder. This is a rebuildable index, not an archive.
It contains local names and identifiers, not transcripts, decision bodies
or raw payloads. Nothing is sent anywhere.

## Build and verify

Run `sykli run` for formatting, Clippy, tests and a linked native build.
Use `cargo build --locked --release` for an optimized executable.
The native typefaces in `fonts/` are Geist and Geist Mono from Google Fonts,
licensed under the SIL Open Font License (both notices included).
