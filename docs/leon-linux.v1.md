# Contract: `leon-linux.v1` (Linux report import)

> **Status:** leon-side spec, WP-12-L companion (register E-25, §10). The
> false-brain `agent-tooling/contracts/` spec + golden fixture remain the
> main agent's scope (register §8 gap 1). This document specifies the shape
> as emitted and read in this repository; it changes no code.

## 1. Purpose and scope

`leon-linux.v1` is the saved snapshot the optional `leon-report` CLI writes
on a Linux machine and the native app imports on another machine
(**Express → Open Linux report…**). It is display data only: no path,
command or event lookup ever comes from the report (`src/linux.rs:1`). An
imported report establishes what the reporting machine recorded, never
execution, authorship, permission or progress on the importing machine.

## 2. Producer

`linux/main.rs` (`leon-report OUTPUT.json CHECKOUT ...`), built from
`linux/Cargo.toml` without the desktop dependencies:

- One checkout per Git clone; duplicate clone or duplicate checkout name is
  refused (exit 1, no file written).
- Reads local Git, `sykli status --json`, `ohjaa review --list --json` and
  the occurrence stores (`false/occurrences` per checkout, the Ohjaa home
  scan) without fetching.
- Writes `OUTPUT.json` with mode 0600, `create_new` — it never overwrites a
  report. Exit 0: written without warnings. Exit 4: partial report written,
  warnings printed to stderr. Exit 1: failure, no report.
- Refuses to write more than 1 MiB ("Report exceeds 1 MiB. Select fewer
  checkouts.").

## 3. Shape

One JSON object:

| Field | Shape | Read bound (consumer) |
| --- | --- | --- |
| `schema` | `"leon-linux.v1"` | exact match, else refused (`src/linux.rs:32`) |
| `host` | string, from `/proc/sys/kernel/hostname`, trimmed | non-empty, ≤255 chars, no control characters |
| `stamp` | `"%Y-%m-%d  %H:%M:%S UTC"` (two spaces before the time) | parsed with exactly that format |
| `repos[]` | `name`, `branch`, `proof`, `status_known`, `changes[]` | see below |
| `work[]` | optional rows, see below | validated per row |
| `decisions` | `[place, title]` string pairs | deserialized as-is |
| `blocked`, `other`, `warnings` | string arrays | deserialized as-is |

`repos[].changes[]` rows carry `subject`, `stamp`, `id`, and `merged_tip` —
null or a 40/64-digit lowercase hex digest; anything else refuses the report.

`work[]` rows carry `work`, `repo`, `at` (RFC 3339), `kind`, `status`,
`commit`, `tree`. A row is refused — refusing the whole report — unless:
`work` is a valid work ID (`wid.` + 32 lowercase hex); `repo` is
`"Ohjaa home"` or one of the report's own `repos[].name`; `commit` and
`tree` are empty or digests; and the `(kind, status, repo)` combination is
exactly one of (`src/linux.rs` `parse()`):

| `kind` | `status` | `repo` | also required |
| --- | --- | --- | --- |
| `check.finished` | `passed` \| `failed` \| `blocked` \| `partial` \| `errored` \| `cached` | not `"Ohjaa home"` | `tree` non-empty |
| `review.verdict` | `fine` \| `look` \| `blocking` | not `"Ohjaa home"` | `tree` and `commit` non-empty |
| `session.traced` | `traced` | not `"Ohjaa home"` | `commit` non-empty |
| `land.merged` | `merged` | not `"Ohjaa home"` | `commit` non-empty |
| `work.started` | `started` | not `"Ohjaa home"` | — |
| `knowledge.proposed` | `proposed` | `"Ohjaa home"` | — |
| `knowledge.accepted` | `accepted` | `"Ohjaa home"` | — |

Work rows are sorted newest first on import.

## 4. Consumer rules

`src/linux.rs` `read()`:

- The file must be a regular file ≤1 MiB; larger or non-regular files are
  refused ("Choose a regular Leon report up to 1 MiB.").
- Incomplete or unsupported reports are refused whole: "Incomplete or
  unsupported Leon Linux report." — never partially displayed.
- `status_known` is recomputed on import: a report cannot supply a missing
  blocker for a checkout it did not observe, and a `proof` token without a
  matching `blocked` entry marks the row not-known and adds the reason.
- When the saved `warnings` list is empty but at least one checkout row is
  not `status_known`, the import adds "The saved report has incomplete
  checkout information." — missing coverage is said, never rendered as an
  empty result.
- Review and approval stops without a recorded hold show **Not saved**,
  never an inferred pass (docs/guide.md, "Linux reports").

## 5. Migration / legacy

There is no version negotiation yet: a document whose `schema` is not
exactly `leon-linux.v1` is refused as unsupported, said to the person
choosing the file, never silently misread. A future `leon-linux.v2` needs a
coordinated producer+consumer change and a dual-read window, per the D-10
rule registered in the false-brain contract register.

## 6. Vectors

- `src/linux.rs` tests: `another_checkout_cannot_supply_a_missing_blocker`,
  `partial_and_stale_saved_proof_reasons_remain_known`,
  `saved_work_is_scoped_to_the_reporting_machine`,
  `report_cannot_silently_drop_missing_coverage`.
- `linux/tests/worktrees.rs`: one clone, two names, refuses to write.
- `linux/main.rs` emitter; `docs/guide.md` "Linux reports";
  `linux/README.md` operator instructions.

## 7. Known gaps

- The transport that moves the report file between machines is private to
  the person and not registered anywhere (register E-25 known gap).
- No golden fixture in false-brain `agent-tooling/contracts/` yet.
