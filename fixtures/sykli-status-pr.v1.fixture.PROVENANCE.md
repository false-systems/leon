# Provenance: `sykli-status-pr.v1.fixture.json`

**This fixture is a byte-identical copy of the producer's own golden
capture**, copied on 2026-12-29 from sykli `origin/main`
(`a9320ce708fe9929e5fb0e5a53c45c7090affdfd`,
`fixtures/sykli-status-pr.v1.fixture.json`) — the capture of
`sykli status --pr 332 --json` from the producer's hermetic world (a bare
origin, a fake `gh`, a fake reviewer), described by the spec
`docs/contracts/sykli-status-pr.v1.md` at the same commit. Byte-identity
was verified with `diff` against `git show origin/main:…` at copy time;
`/fixtures/** -text` in `.gitattributes` keeps the bytes exact on every
checkout, as for the vendored contracts.

The consumer is `src/pr_status.rs` (WP-13, leon#11); its contract test
`producer_fixture_validates_as_a_fresh_fine_record` reads this file with
`include_str!` and validates it field by field.

## Alignment status against the producer's spec (`sykli-status-pr.v1.md`)

Confirmed against the spec at `a9320ce`:

- Field names and nesting: `schema`, `pr`, `head`, `base`, `head_tree`,
  `review{state,level,findings{blocking,look},note_tree,at,overruled}`,
  `gate{state,receipt}`, `ci{state}`, `missing[]`, `warnings[]` — every
  field present, `null` where nothing is recorded.
- `schema` is exactly `"sykli-status-pr.v1"`; `--json` is required with
  `--pr` (the consumer always passes it).
- `review.state` words: `fresh`, `stale`, `unreviewed`, `unreadable`,
  `no-evidence`, `unknown`. The consumer maps `no-evidence` (a kept review
  whose reviewer evidence the pre-push hook refuses) to **unreadable** — a
  verdict is never displayed from it.
- `review.level` ∈ `fine|look|blocking|null`. The consumer displays a level
  **only** from a `fresh` review — stricter than the spec's rule 1 (which
  forbids rendering `unreadable`/`unknown` as a pass). A fresh review
  without a valid level reads as `unreadable` (spec rule 1: any parse
  failure maps to unreadable, never fine).
- `gate.state` ∈ `proven|unproven|unknown`; `ci.state` ∈
  `green|failing|pending|unknown`; words outside these sets read as
  `unknown` for that part (spec rule 1: a consumer that does not understand
  a token must say so, never render it as green).
- `missing` tokens ∈ `owner-word|re-review|gate|ci` in that canonical
  order; `owner-word` renders as "owner word to merge". A word outside the
  set is displayed scrubbed as emitted, never mapped to a verdict.
- Exit codes: `0` the document was emitted (read `missing`); `2` the PR
  could not be resolved at all, no document emitted — the consumer reads
  any non-zero exit as unknown, never as a readable document.
- Fields the producer emits that the consumer deliberately ignores:
  `review.overruled`, `review.note_tree`, `review.at`, `base`, `head_tree`,
  `gate.receipt`, and the top-level `warnings` (the consumer renders its
  own said reasons).

Consumer-side choices that are stricter than the spec (fail-closed, listed
so a reviewer can judge them):

- `pr` must be present and equal the PR number asked for; a record for
  another PR (or naming none) is unreadable.
- The `missing` list must be present and an array of strings — the spec
  keeps every field present, so an absent or malformed list makes the
  record unreadable, never "nothing missing".
- `head` is rendered short (7 chars) beside the review verdict only where
  it is a hex OID of at least 7 characters.
- Findings counts are displayed only when they are JSON numbers.
- A review `level` is displayed only from a `fresh` review.

Consumer-side read scope (ported from the toimija consumer's reviewed
pattern, `toimija src/pr.rs` on main; leon conventions win where they
differ):

- `gh` is asked only where a `[remote "…"]` section's url in the clone's
  own config files has host exactly github.com with a parseable
  owner/repository; a submodule or `insteadOf` url, a local path containing
  the text `github.com`, or a lookalike host does not trigger the read.
- The scope is the remote the branch tracks (`branch.<name>.remote`), else
  origin, else the first remote — the resolution gh itself makes. A scope
  remote observed not to be GitHub is silent absence.
- Only PRs whose head repository matches that remote are displayed — a
  fork's PR with the same branch name is silent absence; a listed PR whose
  head repository gh did not name is unknown, never displayed. The read
  passes `--limit 100` and `--repo github.com/<owner>/<repo>` so a
  different gh default repository or `GH_HOST` cannot move the lookup.
- The config files are read from disk (common config, the worktree's own
  config, then `config.worktree` where `extensions.worktreeConfig` is
  set), never through a git process, and raw remote urls and configured
  remote values are never echoed into diagnostics — they can carry
  embedded credentials.
- **Leon's config parser is a deliberately strict subset of git's syntax**
  (plain `key = value` lines, quoted values, comments; no line
  continuations, no deprecated dotted section headers, no includes): any
  form it does not understand inside a scope-deciding section
  (`remote`, `branch`, `extensions`, `include`) makes the scope
  unverifiable — the consumer says unknown WITHOUT asking `gh`, never
  guesses. Repos using includes or exotic config syntax get
  `PR state: unknown` rather than a block. Flagged for the owner: this is
  stricter than git itself and than the toimija consumer's parser.
- The `sykli status --pr N --json` read is pinned to the same remote by
  name with `--remote <name>`, so sykli cannot resolve the PR number in a
  different default repository. An old sykli that does not know `--pr` or
  `--remote` fails the read, which reads as unknown — fail-closed.
- Both reads run through leon's bounded child runner (10 s / 1 MiB per
  stream, kill + reap + said — LEON-PROC, `src/child.rs` via
  `src/local.rs`), and the whole slice is projection-only: it writes
  nothing, fetches nothing, posts nothing.

## Note for the main agent

The producer's spec names its consumers as "`toimija` (graph, pending) and
any agent that can run `gh`". This slice wires leon's cockpit (the Express
briefing and the checkouts lane) per leon#11; any further leon surface is
a follow-up decision for the owner.
