# Leon's contract reads and read scope (WP-12-L)

> **Status:** WP-12-L companion document, 28 December 2026. Registers
> Leon's reads of the other tools' artifacts per the D-10 read-scope rule,
> with the owner's OQ-7 answer (register ALL listed reads) applied to the
> two private-adjacent reads (§3). The read-scope register itself lives in
> false-brain (`agent-tooling/contracts/`, main agent's scope); this document
> is Leon's side of it. Register IDs (E-…) cite the false-brain
> `contract-register.md` draft. Nothing here changes a producer or a shape.

## 1. Vendored contracts (E-27, E-28; owner answer OQ-6)

Leon vendors both shared contracts like the other four tools, each with a
machine-checked pin written only by its `scripts/vendor-*.sh` and verified
in the `test` gate task:

| Contract | Vendored at | Pin | Writer | Gate check |
| --- | --- | --- | --- | --- |
| `sdlc.v1` dictionary + vectors (E-27) | `vendor/sdlc.v1/` | `vendor/sdlc.v1.contract` | `scripts/vendor-sdlc-contract.sh` (the same `scripts/sdlc-vendor` tool as the four tools) | `sh scripts/vendor-sdlc-contract.sh --check` |
| false-protocol v0.2.1 occurrence envelope definition (E-28) | `vendor/false-protocol/src/occurrence/{event,types,time,store}.rs` | `vendor/false-protocol.contract` | `scripts/vendor-false-protocol.sh` → `scripts/false-protocol-vendor` (Rust, same shape as `scripts/sdlc-vendor`: inventory before replace, staged publish with rollback) | `sh scripts/vendor-false-protocol.sh --check` |

Both pins are at the same upstream commits as the other tools:
`sdlc.v1` at false-brain `35cccb510c0b3726566de29333c5fa82e34c9964`
(byte-identical copies and pin), the envelope definition at false-protocol
`9a7df9f66d6e827b8ae3cf6aa147744012bf61e5` (tag `v0.2.1`). `-text` in
`.gitattributes` keeps the vendored bytes exact.

Leon keeps no `src/occurrence/protocol.rs` copy like the four tools; its
envelope checks are inline in `src/raw.rs` (`Event::parse`, `scan`). The
E-28 pin therefore vendors the upstream definition those checks follow, and
`src/tests.rs` `envelope_reads_match_the_vendored_false_protocol_definition`
fails when a re-vendored definition no longer carries what the read assumes
(field presence, severity tokens, `{id}.json` store naming, RFC 3339 —
presence, not semantics). The `sdlc.v1` read side is pinned by
`vendored_dictionary_declares_exactly_the_event_kinds_leon_reads` and
`declared_kinds_parse_with_their_valid_payload_and_undeclared_pairs_are_refused`
in `src/tests.rs`, plus the vendored `vectors.rs` compiled into the test
build so its own payload tests run in Leon's gate. These are conformance
tests: the runtime read is unchanged, and runtime dictionary enforcement
would be a separate owner decision.

## 2. Public contract reads (registered in false-brain)

| Read | Contract | Where | Pin |
| --- | --- | --- | --- |
| `sykli status --json` | `sykli-branch-status.v1` (E-02) | `src/brief.rs:106-112` | schema filter `src/brief.rs:199` |
| `sykli status --commit HEAD --json` | `sykli-commit-status.v1` + shadow `sykli-commit-status.v2` (E-03/E-04, CL-02-L L-1) | `src/commit_status.rs` `read()`, wired into `Brief::read()` | per-document exact allowlist `src/commit_status.rs` `evaluate()`; unsupported schema → warning + proof unavailable (L-2) |
| `sykli status --run ID --json` | `sykli-run-status.v1` (E-05) | `src/ui/live/checks.rs:56-66` | schema check `src/ui/live/checks.rs:10`; `.v2` refused (test `:375`) |
| `gh pr list` (one bounded read) + `sykli status --pr N --json --remote NAME` | `sykli-status-pr.v1` (WP-13, leon#11) | `src/pr_status.rs` `lines()`, composed at the Express refresh (`src/ui/briefing.rs`) | schema + per-part token validation in `record_from()`; a failed or unvalidating read says unknown on the repo's PR line, never a verdict; no open PR / observed detached HEAD / no GitHub remote → silent absence |
| `ohjaa review --list --json` | `ohjaa-pending.v1` (E-13) | `src/brief.rs:155-161` | schema filter `src/brief.rs:199` |
| `toimija sessions --json` | unversioned → `toimija-sessions.v1` (E-11) | `src/ui/live.rs:360-376` | dual-read gate `src/ui/live.rs:315-328` (§4) |
| occurrence files `false/occurrences/*.json` | `sdlc.*` envelope (E-07) | `src/raw.rs:227+` | envelope checks `src/raw.rs:54-70`; dictionary conformance §1 |
| Linux report import | `leon-linux.v1` (E-25) | `src/linux.rs:18-32` | schema check `src/linux.rs:32`; spec `docs/leon-linux.v1.md` |

Unsupported versions are a said gap at the consumer, never a silent
misread: a schema-mismatched document is refused whole with a warning.

**WP-13 (leon#11) read scope.** The PR-status slice adds two reads,
registered here per the D-10 rule: one bounded `gh pr list` (a public
GitHub read of the scope remote's open PRs for the checked-out branch,
pinned with `--repo github.com/<owner>/<repo>` parsed from the clone's own
config files — raw urls and configured remote values are never echoed into
diagnostics, they can carry embedded credentials) and one bounded
`sykli status --pr N --json --remote NAME` (pinned to the same remote by
name, so sykli cannot resolve the number in a different default
repository). The remote scope is resolved from the clone's config files in
git's own order (common config, the worktree's own config, then
`config.worktree` where `extensions.worktreeConfig` is set); leon's parser
is a deliberate strict subset of git's config syntax — any form it does
not understand inside a scope-deciding section says unknown WITHOUT asking
`gh` (see `fixtures/sykli-status-pr.v1.fixture.PROVENANCE.md`). Both reads
ride the LEON-PROC bounded runner (10 s / 1 MiB per stream). A hard cap of four
checkout readers overlaps independent reads without unbounded process fan-out,
and results are restored to checkout order. One absolute 10 s deadline covers
the whole PR-status pass: queued reads do not start after it, late results say
unknown, and each child uses the earlier of that deadline and its own limit. The
slice is projection-only — it writes nothing, fetches nothing, posts nothing —
and never touches the branch-status proof, which stays the proof source. The
read runs only in the desktop cockpit, composed at the Express refresh:
`Brief::read` is shared with the offline Linux reporter, which composes no
PR context and makes no network read (the report format carries none). The
producer's golden fixture is copied byte-identical to `fixtures/` with a
provenance note, and `src/pr_status.rs`'s contract test validates it.

## 3. Read scope — private-adjacent reads (owner answer OQ-7: registered)

Per the owner's OQ-7 answer, both of Leon's private-adjacent reads are
registered here explicitly:

- **E-18 — Leon scans the Ohjaa home for `knowledge.*` occurrences.**
  `src/main.rs:65-71` resolves the Ohjaa home as `$XDG_CONFIG_HOME/ohjaa`
  (absolute) else `~/.config/ohjaa`; `src/store.rs:192` scans it as the
  machine root (`scan("Ohjaa home", &self.knowledge, true)`), and
  `src/raw.rs:227+` reads `<home>/occurrences/*.json` (`.json` files only,
  ≤200 files, ≤64 KiB each, file stem must equal the occurrence id), parsing
  `("ohjaa", "knowledge.proposed" | "knowledge.accepted")`
  (`src/raw.rs:192-201`). Read scope: occurrence files in the Ohjaa home
  only — no proposal bodies, no other Ohjaa state. Occurrences are raw
  facts; no proof, policy or admission is inferred from them. The same scan
  runs in the Linux reporter (`linux/main.rs`, Ohjaa home under the same
  config resolution).
- **E-12 — Leon reads Toimija's state-dir work titles.**
  `src/store.rs:54-96` `load_titles()` reads
  `TOIMIJA_STATE_DIR`, else `$XDG_STATE_HOME/toimija`, else
  `~/.local/state/toimija`, then `.toimija/work/<id>` — only for work IDs
  already present in the scanned events, files ≤640 bytes, titles ≤160
  chars, control characters (and U+2028/U+2029) refused. Titles are display
  data only: never written to SQLite, never synced, never sent anywhere
  (`Snapshot.titles` is "Display only; never part of sync or the on-disk
  schema", `src/store.rs:17-18`; `docs/guide.md` "Express"). A work ID or
  title is correlation, never progress or permission proof.

## 4. E-11 consumer pin — `toimija sessions --json` dual-read

Owner answer OQ-5: consumers dual-read the unversioned document and the
versioned `"schema": "toimija-sessions.v1"` document before any shape
change. Leon's read (`src/ui/live.rs:360-376` runs `toimija sessions --json`,
plus `--outside-repos` for the workspace row, accepting exit 0 or 4) now
gates on the schema at the top of `ingest` (`src/ui/live.rs:315-328`):

- no `schema` key — the current unversioned producer — reads as before;
- `"schema": "toimija-sessions.v1"` reads with the same field shape;
- any other `schema` value (including explicit null) is refused as
  `"<repo>: unsupported sessions schema"`: a said gap, the scan marked
  partial, no session ingested.

Pinned by `src/ui/live.rs` test
`sessions_dual_read_unversioned_and_v1_and_refuse_other_schemas`. The
producer-side version/negotiation path is WP-12-T scope; Leon's read follows
whatever field shape `toimija-sessions.v1` declares, and a shape change
still needs the dual-read window the D-10 rule requires.

## 5. OQ-10 verification report — Leon's read of `sykli-commit-status.v2`

Read-only verification, 28 December 2026, against leon `51257a1` and sykli
`6de7edc`. **At that point Leon had no `sykli-commit-status` read at all**:
no `sykli status --commit` invocation existed anywhere in `src/`, `linux/`,
`tests/` or `docs/` (grep-verified). **Updated 2026-12-29 (CL-02-L, L-1…L-5,
owner-authorized):** `src/commit_status.rs` now adds exactly that read as a
cross-check on the branch-status proof — document-level dual-read of
`sykli-commit-status.v1` + shadow `sykli-commit-status.v2` (L-6: no raw CL-01
envelope parsing), per-document exact allowlist with fail-closed version
negotiation (L-2), verdict mapping where a v2 `unknown` or any
`evidence_gaps[]` entry with `affects_current: true` forces "proof
unavailable" + Unknown station despite a readable branch verdict (L-3),
projection-only (L-4: no occurrence-file or SQLite writes), gap text with
safe identifiers only, max 3 lines + "+N more", terminal controls scrubbed
(L-5). The branch-status v1 document remains the proof source (L-1); the
historical `sdlc.*` v1 contract is unchanged (L-7). The read rides the
on-demand Express refresh inside `Brief::read()` (L-10) through the same
bounded child runner (10 s / 1 MiB, LEON-PROC).

The one coupling to a commit-status default switch was indirect at the
time of the original verification: `sykli-branch-status.v1`'s per-branch
`proof` is the verdict `status --commit` gives (sykli
`src/status.rs:925-928`), but the branch surface never takes the v2
projector — sykli `src/status.rs:32-34` ("the branch surface never takes
it (it stays v1)") and the `status_of(..., v2: false, ..)` call at
`src/status.rs:1172-1179`. **Since CL-02-L (2026-12-29), Leon also reads
`status --commit` directly** (`src/commit_status.rs`, dual-reading v1 +
shadow v2 per L-1/L-2), so a v2 default switch for `--commit` now changes
a document Leon reads: the dual-read allowlist already accepts both
`sykli-commit-status.v1` and `sykli-commit-status.v2`, and a producer
default switch needs no Leon-side change — but the shadow-window
dual-read must stay until every consumer has migrated (D-10).

The v2 entry shape (sykli `src/status.rs:755-769`) keeps `judgement` and
carries only a repo-relative-or-null `path` (no absolute receipt paths; the
v1 `current[].receipt` path field is gone). Leon reads no receipt paths —
that direct read is Toimija's edge (register index row 21) — so the path
change needs nothing on Leon's side.

What Leon would need if the branch surface itself ever moved to v2 verdict
tokens or a `sykli-branch-status.v2` schema: nothing today.
`proof_reason` (`src/brief.rs:34-45`) maps `proven`, `failed`, `conflict`,
`none`, `pending`, `partial` and `stale`, and treats any other token as a
visible "proof unavailable" warning with `status_known` false, never as
proof. The v1 `passed` verdict never reaches Leon as `passed`: the branch
surface translates it to `proven` before emitting (sykli
`src/status.rs:1190`), and v2's `proven` token maps directly; were a
`passed` or v2 `unknown` token to arrive, Leon would warn, not display
(pinned by `src/brief.rs` tests
`unrecognized_proof_token_is_a_visible_warning` and
`proof_token_table_maps_recognized_reasons_and_unknown_warnings`). The
schema filter (`src/brief.rs:199`) refuses a bumped document wholesale with
a said warning. A dual-read to keep displaying proof across such a switch
would be a coordinated consumer change with its own owner decision — not
required by the commit-status v2 default switch itself. Separately, and
unrelated to commit-status, Leon refuses `sykli-run-status.v2`
(`src/ui/live/checks.rs:10,375`); any run-status v2 needs its own
coordinated consumer change (register E-05).

## 6. Open points for the owner / main agent

- Runtime enforcement of the vendored `sdlc.v1` dictionary on Leon's read
  path (today: conformance tests only, §1) — a behavior change needing its
  own decision.
- Leon's PR-status config parser (`src/pr_status.rs`) is a strict subset of
  git's config syntax: repos using includes, line continuations or exotic
  config forms read `PR state: unknown` rather than a block (fail-closed,
  flagged in `fixtures/sykli-status-pr.v1.fixture.PROVENANCE.md`).
  Widening it toward git's full syntax is an owner decision.
- The field guide's "No network" claim was amended for the cockpit's one
  bounded `gh` read (leon#11 mandates the read; the guide now documents it
  precisely, and the Linux reporter makes none). The guarantee change needs
  the owner's word.
- The false-brain-side spec + golden fixture for `leon-linux.v1` (register
  §8 gap 1) and the report transport registration (E-25 known gap).
- The read-scope register entry in false-brain naming E-18/E-12 as
  registered per the OQ-7 answer (main agent's scope; this document is
  Leon's side).
