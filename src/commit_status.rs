//! The `sykli status --commit HEAD --json` dual-read (CL-02-L, L-1…L-5,
//! ratified 2026-12-28; owner authorized this slice 2026-12-29).
//!
//! Leon today reads only `sykli status --json` (`sykli-branch-status.v1`)
//! for current proof; no code path read `sykli status --commit` at all
//! (docs/contracts.md §5). This module adds that read as a **cross-check**
//! on the branch-status proof (L-1): the branch document stays the proof
//! source, and the commit-status document can only make the display more
//! conservative — force "proof unavailable" + Unknown station (L-3) or add
//! visible warnings — never replace a readable branch proof with a more
//! optimistic one.
//!
//! Document-level dual-read only (L-6): the JSON document is read and
//! version-negotiated; leon does NOT parse raw CL-01 envelopes from domain
//! stores in this slice, so no canonical-form or SHA-256 code is needed.
//!
//! Version negotiation (L-2, X-5): a per-document exact allowlist —
//! `sykli-commit-status.v1` and the opt-in shadow `sykli-commit-status.v2`
//! — and anything else is a visible warning with `proof_unavailable` set,
//! never a silent downgrade, never green.
//!
//! Verdict mapping (L-3): only the shadow v2 can express `unknown` and
//! structured `evidence_gaps`. A v2 verdict `unknown`, or any
//! `evidence_gaps[]` entry with `affects_current: true`, forces
//! `proof_unavailable` despite a readable verdict; `affects_current: false`
//! gaps stay warnings. A v1 document refuses (exit 2) on a current-affecting
//! gap instead of emitting one, so a parseable v1 document carries no
//! current-affecting gap; its `unreadable_runs` list is historical and
//! surfaces as a warning.
//!
//! Gap text (L-5, X-6, D-16): ratified safe identifiers only — the v2
//! `code`, `scope`, `run`, `record` and `message` fields, which the producer
//! already sanitizes; this consumer scrubs terminal control characters and
//! reduces anything reading as an absolute path to its basename (defense in
//! depth — the consumer cannot know the producer's private roots, so a
//! token-level heuristic bounds what a forged document can smuggle in). At
//! most 3 gap lines per repo plus a "+N more" line.
//!
//! Projection-only (L-4): this read writes nothing — no occurrence file, no
//! SQLite row. Unknown clears current proof in the display projection only;
//! history stays readable (ARC-004). The historical contract is unchanged
//! (L-7): `sdlc.*` v1 only, existing outcome whitelist.
//!
//! The read rides the on-demand Express refresh inside `Brief::read()`
//! (L-10), through the same bounded child runner as every other external
//! read (10 s / 1 MiB per stream, LEON-PROC); no new exit codes (X-7).

use crate::local::{BoundedOutput, local};
use serde_json::Value;
use std::path::Path;

/// The per-document exact allowlist (L-2). The v2 schema is the opt-in
/// shadow projector (`SYKLI_COMMIT_STATUS_V2=1`, default off); a consumer
/// dual-reads both during the shadow window (X-2: no producer switch).
pub const V1_SCHEMA: &str = "sykli-commit-status.v1";
pub const V2_SCHEMA: &str = "sykli-commit-status.v2";

/// The recognized v1 verdict tokens (sykli-commit-status.v1.md).
const V1_VERDICTS: &[&str] = &["passed", "failed", "conflict", "pending", "none"];

/// The recognized v2 verdict tokens (sykli-commit-status.v2 draft):
/// `proven`, `failed`, `conflict`, `none`, `pending`, `partial`, `unknown`.
/// `stale` is legacy recognition only, never emitted by the producer.
const V2_VERDICTS: &[&str] = &[
    "proven", "failed", "conflict", "none", "pending", "partial", "unknown",
];

/// The most gap lines shown per repo before "+N more" (L-5).
const MAX_GAP_LINES: usize = 3;

/// The outcome of reading one `sykli status --commit HEAD --json` document.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CommitStatus {
    /// L-2/L-3: the document forces "proof unavailable" + Unknown station —
    /// an unsupported schema, an unrecognized verdict token, a v2 `unknown`
    /// verdict, or any `evidence_gaps[]` entry with `affects_current: true`.
    pub proof_unavailable: bool,
    /// L-5: display lines for ALL gaps (current-affecting and non-current),
    /// capped at [`MAX_GAP_LINES`] total plus a "+N more" line — current-
    /// affecting lines first. Safe identifiers only. Always surfaced as
    /// warnings by `apply_commit_status`.
    pub gap_lines: Vec<String>,
    /// Visible warnings: bare `unknown` verdict, read failures, version
    /// negotiation, non-zero exit, producer stderr.
    pub warnings: Vec<String>,
}

/// Scrub terminal control characters from a producer-supplied string
/// (L-5, D-16). Newlines and tabs are kept: they are layout, not controls.
fn scrub(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// Reduce one token that reads as an absolute path to its basename, or
/// return `None` when the token is not an absolute path. Leading wrappers
/// — quotes, backticks, opening brackets, `key=` prefixes — are stripped
/// first so a path cannot hide behind them (review look: quoted or
/// `path=`-prefixed absolute paths survived the first spelling). Trailing
/// path separators and sentence punctuation are trimmed, mirroring the
/// end-of-path character set in sykli's `sanitize` (`src/evaluate.rs`).
fn basename_of(token: &str) -> Option<&str> {
    let mut rest = token.trim_start_matches(['"', '\'', '`', '(', '[', '{']);
    // Strip key=value prefixes repeatedly (review look: a single split
    // left nested assignments like option=path=/Users/yair/private/file
    // intact). Split at the FIRST '=' and only when the key contains no
    // '/' (so a path segment that happens to contain '=' is not mangled).
    // Each iteration strictly shortens the string, so this terminates.
    loop {
        let trimmed = rest.trim_start_matches(['"', '\'', '`']);
        match trimmed.split_once('=') {
            Some((key, value)) if !key.contains('/') && !value.is_empty() => {
                rest = value;
            }
            _ => {
                rest = trimmed;
                break;
            }
        }
    }
    if !rest.starts_with('/') {
        return None;
    }
    let trimmed = rest.trim_end_matches(['/', '"', '\'', '`', ':', ',', ')', ']', '}', '.']);
    if trimmed.is_empty() {
        return Some("?");
    }
    Some(trimmed.rsplit('/').next().unwrap_or(trimmed))
}

/// A safe identifier from a producer string (L-5, X-6): terminal
/// controls removed, all whitespace collapsed to single spaces (review
/// look: preserved newlines in `code`/`scope`/`run`/`record` let one gap
/// exceed the display cap), then an absolute path reduced to its
/// basename — the same spelling the sykli v2 projector's `safe` closure
/// uses (sykli `src/status.rs`, second adversarial review L1).
pub(crate) fn safe_identifier(text: &str) -> String {
    let collapsed = scrub(text).split_whitespace().collect::<Vec<_>>().join(" ");
    basename_of(&collapsed).unwrap_or(&collapsed).to_owned()
}

/// Scrub a producer message for display (L-5, D-16, X-6): terminal
/// controls removed, and any whitespace-delimited token reading as an
/// absolute path reduced to its basename. The v2 producer already
/// sanitizes paths from messages; this is consumer-side defense in depth
/// against a forged or buggy producer. All whitespace — newlines and tabs
/// included — collapses to single spaces so one gap message can never
/// occupy more than one display line (review look: preserved newlines let
/// a single gap bypass the combined three-line cap).
pub(crate) fn scrub_message(text: &str) -> String {
    scrub(text)
        .split_whitespace()
        .map(|token| basename_of(token).unwrap_or(token))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One v2 `evidence_gaps[]` entry as a display line (L-5): the ratified
/// safe identifiers — `code`, `scope`, `run`, `record` — and the scrubbed
/// `message`. Never an absolute path; the repo-relative `path` field is
/// deliberately not shown (it adds no safe identifier the record basename
/// does not already carry, and a forged document must not smuggle one in).
fn gap_line(gap: &Value) -> String {
    let code = safe_identifier(gap["code"].as_str().unwrap_or("unknown"));
    let scope = safe_identifier(gap["scope"].as_str().unwrap_or("unknown"));
    let mut line = format!("{code} ({scope})");
    if let Some(run) = gap["run"].as_str() {
        line.push_str(&format!(" · run {}", safe_identifier(run)));
    }
    if let Some(record) = gap["record"].as_str() {
        line.push_str(&format!(" · record {}", safe_identifier(record)));
    }
    if let Some(message) = gap["message"].as_str() {
        let message = scrub_message(message);
        if !message.is_empty() {
            line.push_str(&format!(": {message}"));
        }
    }
    line
}

/// Pure evaluation of one parsed commit-status document (L-1…L-3, L-5).
/// `name` prefixes warning lines; the document's own fields are trusted
/// only after the per-field safe-identifier reduction above.
pub fn evaluate(doc: &Value, name: &str) -> CommitStatus {
    let mut result = CommitStatus::default();
    // L-2: per-document exact allowlist; anything else fails closed.
    let schema = doc["schema"].as_str().unwrap_or("");
    match schema {
        V1_SCHEMA => evaluate_v1(doc, name, &mut result),
        V2_SCHEMA => evaluate_v2(doc, name, &mut result),
        other => {
            result.warnings.push(if other.is_empty() {
                format!("{name}: commit-status report has no schema")
            } else {
                format!("{name}: unsupported commit-status schema {other:?}")
            });
            result.proof_unavailable = true;
        }
    }
    result
}

/// A v1 document: five wire verdicts, no `evidence_gaps`. The v1 projector
/// refuses (exit 2) on a current-affecting gap rather than emitting a
/// misleading document, so a parseable v1 document carries none; its
/// `unreadable_runs` entries are historical and stay warnings.
fn evaluate_v1(doc: &Value, name: &str, result: &mut CommitStatus) {
    let verdict = doc["verdict"].as_str().unwrap_or("");
    if !V1_VERDICTS.contains(&verdict) {
        result.warnings.push(if verdict.is_empty() {
            format!("{name}: commit-status report has no verdict")
        } else {
            format!("{name}: unrecognized commit-status verdict {verdict:?}")
        });
        result.proof_unavailable = true;
    }
    if let Some(unreadable) = doc["unreadable_runs"].as_array()
        && !unreadable.is_empty()
    {
        result.warnings.push(format!(
            "{name}: {} unreadable run(s) in commit status (historical)",
            unreadable.len()
        ));
    }
}

/// A v2 shadow document: the native `unknown` verdict and structured
/// `evidence_gaps` (L-3). A verdict `unknown`, or any gap with
/// `affects_current: true`, forces `proof_unavailable` despite a readable
/// verdict; `affects_current: false` gaps stay visible but do not force
/// unknown. All gap lines — current and non-current — share one L-5 cap
/// of MAX_GAP_LINES per repo plus "+N more" (review blocking: non-current
/// gaps previously bypassed the cap entirely and could flood the display).
fn evaluate_v2(doc: &Value, name: &str, result: &mut CommitStatus) {
    let verdict = doc["verdict"].as_str().unwrap_or("");
    if verdict == "unknown" {
        result.proof_unavailable = true;
        // L-3 / review blocking: a bare `unknown` verdict with no gaps
        // must still produce a visible warning — never render as complete
        // coverage with no said reason.
        result
            .warnings
            .push(format!("{name}: commit proof is unknown"));
    } else if !V2_VERDICTS.contains(&verdict) {
        result.warnings.push(if verdict.is_empty() {
            format!("{name}: commit-status report has no verdict")
        } else {
            format!("{name}: unrecognized commit-status verdict {verdict:?}")
        });
        result.proof_unavailable = true;
    }
    if let Some(gaps) = doc["evidence_gaps"].as_array() {
        // Collect current-affecting and non-current gap lines separately;
        // current-affecting lines are displayed first (they decide the
        // verdict, non-current ones are context).
        let mut current_lines = Vec::new();
        let mut non_current_lines = Vec::new();
        for gap in gaps {
            let line = gap_line(gap);
            if gap["affects_current"].as_bool().unwrap_or(false) {
                result.proof_unavailable = true;
                current_lines.push(line);
            } else {
                non_current_lines.push(line);
            }
        }
        // L-5: one combined cap — MAX_GAP_LINES gap lines per repo total,
        // current-affecting first, then "+N more".
        let total = current_lines.len() + non_current_lines.len();
        let shown_current = current_lines.len().min(MAX_GAP_LINES);
        let shown_non_current = (MAX_GAP_LINES - shown_current).min(non_current_lines.len());
        let hidden = total - shown_current - shown_non_current;
        result
            .gap_lines
            .extend(current_lines.into_iter().take(shown_current));
        result
            .gap_lines
            .extend(non_current_lines.into_iter().take(shown_non_current));
        if hidden > 0 {
            result.gap_lines.push(format!("+{hidden} more"));
        }
    }
}

/// Read `sykli status --commit <head> --json` bounded and dual-read the
/// document (L-1). The command rides the same bounded runner as every
/// other external read (10 s / 1 MiB per stream); a spawn failure, timeout
/// or over-cap degrades the display exactly as the existing reads do.
///
/// Exit codes (X-7: no new codes): a non-zero exit is surfaced as a
/// warning and the document is still read when stdout parses — a non-zero
/// exit never silently discards a readable document (the T4-style loss
/// risk the record flags at brief.rs:190-196 for the branch read; the
/// commit-status read does not repeat it).
pub fn read(path: &Path, name: &str, head: &str) -> CommitStatus {
    let mut result = CommitStatus::default();
    let out = match local("sykli", path)
        .args(["status", "--commit", head, "--json"])
        .output_bounded()
    {
        Err(err) => {
            result
                .warnings
                .push(format!("{name}: cannot run sykli status --commit: {err}"));
            result.proof_unavailable = true;
            return result;
        }
        Ok(out) => out,
    };
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        let line = scrub_message(line);
        if !line.is_empty() {
            result.warnings.push(format!("{name}: {line}"));
        }
    }
    if !out.status.success() {
        result.warnings.push(format!(
            "{name}: sykli status --commit returned {}",
            out.status
        ));
    }
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(doc) => {
            let evaluated = evaluate(&doc, name);
            result.proof_unavailable = evaluated.proof_unavailable;
            result.gap_lines = evaluated.gap_lines;
            result.warnings.extend(evaluated.warnings);
        }
        Err(_) => {
            result
                .warnings
                .push(format!("{name}: cannot read sykli commit-status report"));
            result.proof_unavailable = true;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v1(verdict: &str) -> Value {
        json!({
            "schema": "sykli-commit-status.v1",
            "commit": "aaa",
            "tree": "ttt",
            "verdict": verdict,
            "conflict": null,
            "current": [],
            "historical": [],
            "runs": [],
            "unreadable_runs": [],
            "trust": "…"
        })
    }

    fn v2(verdict: &str, gaps: Value) -> Value {
        json!({
            "schema": "sykli-commit-status.v2",
            "commit": "aaa",
            "tree": "ttt",
            "verdict": verdict,
            "conflict": null,
            "evidence_gaps": gaps,
            "current": [],
            "historical": [],
            "runs": [],
            "trust": "…"
        })
    }

    fn gap(code: &str, affects_current: bool) -> Value {
        json!({
            "code": code,
            "run": "d62ecb2a024a858c1331b4782f00c3312df4c68bfe3f2e09311fcdee0d0522fb",
            "record": "00000000000000000001.json",
            "path": null,
            "scope": "clone-unknown",
            "affects_current": affects_current,
            "message": "records/00000000000000000001.json: expected value"
        })
    }

    // L-1: both schema versions are read; the allowlist is exact (L-2).
    #[test]
    fn dual_reads_v1_and_v2_and_refuses_every_other_schema() {
        for (schema, verdict) in [
            ("sykli-commit-status.v1", "passed"),
            ("sykli-commit-status.v2", "proven"),
        ] {
            let doc = json!({"schema": schema, "verdict": verdict});
            let result = evaluate(&doc, "demo");
            assert!(!result.proof_unavailable, "{schema}");
            assert!(
                result.warnings.is_empty(),
                "{schema}: {:?}",
                result.warnings
            );
        }
        for doc in [
            json!({"schema": "sykli-commit-status.v3", "verdict": "passed"}),
            json!({"schema": "sykli-branch-status.v1", "verdict": "passed"}),
            json!({"schema": null, "verdict": "passed"}),
            json!({"verdict": "passed"}),
            json!({"schema": "", "verdict": "passed"}),
        ] {
            let result = evaluate(&doc, "demo");
            assert!(result.proof_unavailable, "{doc}");
            assert!(!result.warnings.is_empty(), "{doc}");
        }
    }

    // L-2: an unsupported schema is a visible warning, never green.
    #[test]
    fn unsupported_schema_is_a_said_gap_not_a_silent_downgrade() {
        let result = evaluate(&json!({"schema": "sykli-commit-status.v9"}), "demo");
        assert!(result.proof_unavailable);
        assert_eq!(
            result.warnings,
            ["demo: unsupported commit-status schema \"sykli-commit-status.v9\""]
        );
        let result = evaluate(&json!({"verdict": "passed"}), "demo");
        assert!(result.proof_unavailable);
        assert_eq!(
            result.warnings,
            ["demo: commit-status report has no schema"]
        );
    }

    // L-3: every recognized v1 verdict is readable and forces nothing.
    #[test]
    fn v1_recognized_verdicts_are_readable_and_force_nothing() {
        for verdict in ["passed", "failed", "conflict", "pending", "none"] {
            let result = evaluate(&v1(verdict), "demo");
            assert!(!result.proof_unavailable, "{verdict}");
            assert!(
                result.warnings.is_empty(),
                "{verdict}: {:?}",
                result.warnings
            );
            assert!(result.gap_lines.is_empty(), "{verdict}");
        }
    }

    // L-2/L-3: an unrecognized verdict token fails closed on both versions.
    #[test]
    fn unrecognized_verdict_tokens_fail_closed_on_both_versions() {
        for doc in [
            v1("proven"),  // v2 token on the v1 wire
            v1("unknown"), // no native unknown on v1
            v1("stale"),
            v1(""),
            v2("passed", json!([])), // v1 token on the v2 wire
            v2("stale", json!([])),  // legacy recognition only, never emitted
            v2("", json!([])),
        ] {
            let result = evaluate(&doc, "demo");
            assert!(result.proof_unavailable, "{doc}");
            assert!(
                result.warnings.iter().any(|w| w.contains("verdict")),
                "{doc}: {:?}",
                result.warnings
            );
        }
    }

    // L-3: a v2 `unknown` verdict forces proof unavailable by itself, and
    // always produces a visible warning (review blocking: a bare unknown
    // must never render as complete coverage with no said reason).
    #[test]
    fn v2_unknown_verdict_forces_proof_unavailable() {
        let result = evaluate(&v2("unknown", json!([])), "demo");
        assert!(result.proof_unavailable);
        assert!(result.gap_lines.is_empty());
        assert_eq!(result.warnings, ["demo: commit proof is unknown"]);
    }

    // L-3: every other recognized v2 verdict is readable on its own.
    #[test]
    fn v2_recognized_verdicts_without_gaps_are_readable() {
        for verdict in ["proven", "failed", "conflict", "none", "pending", "partial"] {
            let result = evaluate(&v2(verdict, json!([])), "demo");
            assert!(!result.proof_unavailable, "{verdict}");
            assert!(
                result.warnings.is_empty(),
                "{verdict}: {:?}",
                result.warnings
            );
        }
    }

    // L-3: an affects_current:true gap forces proof unavailable despite a
    // readable verdict; the gap line carries safe identifiers only.
    #[test]
    fn current_affecting_gap_forces_unknown_despite_readable_verdict() {
        let doc = v2("proven", json!([gap("unreadable_journal", true)]));
        let result = evaluate(&doc, "demo");
        assert!(result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 1);
        let line = &result.gap_lines[0];
        assert!(line.contains("unreadable_journal"), "{line}");
        assert!(line.contains("clone-unknown"), "{line}");
        assert!(
            line.contains("d62ecb2a024a858c1331b4782f00c3312df4c68bfe3f2e09311fcdee0d0522fb"),
            "{line}"
        );
        assert!(line.contains("00000000000000000001.json"), "{line}");
        assert!(!line.contains("/Users/"), "{line}");
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    // L-3: affects_current:false gaps do NOT force unknown — they stay
    // visible as gap lines (always surfaced as warnings by
    // apply_commit_status) but leave proof_unavailable false.
    #[test]
    fn non_current_gaps_stay_visible_without_forcing_unknown() {
        let doc = v2(
            "proven",
            json!([
                gap("unreadable_receipt", false),
                gap("evaluation_error", false)
            ]),
        );
        let result = evaluate(&doc, "demo");
        assert!(!result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 2);
        assert!(result.gap_lines[0].contains("unreadable_receipt"));
        assert!(result.gap_lines[1].contains("evaluation_error"));
        assert!(result.warnings.is_empty());
    }

    // L-3: a current-affecting gap dominates every readable verdict,
    // exactly as sykli's `select` rules (evaluate.rs: a current-affecting
    // gap dominates everything, conflict included).
    #[test]
    fn gap_dominates_every_readable_verdict() {
        for verdict in ["proven", "failed", "conflict", "none", "pending", "partial"] {
            let doc = v2(verdict, json!([gap("unreadable_run", true)]));
            let result = evaluate(&doc, "demo");
            assert!(result.proof_unavailable, "{verdict}");
            assert_eq!(result.gap_lines.len(), 1, "{verdict}");
        }
    }

    // L-5: at most 3 gap lines per repo, then "+N more".
    #[test]
    fn gap_lines_are_capped_at_three_plus_more() {
        let gaps: Vec<Value> = (0..5)
            .map(|i| {
                let mut g = gap("unreadable_receipt", true);
                g["record"] = json!(format!("record-{i}.json"));
                g
            })
            .collect();
        let result = evaluate(&v2("unknown", json!(gaps)), "demo");
        assert!(result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 4);
        assert_eq!(result.gap_lines[3], "+2 more");
        for line in &result.gap_lines[..3] {
            assert!(line.contains("unreadable_receipt"), "{line}");
        }
        // Exactly 3 needs no "+N more" line.
        let gaps: Vec<Value> = (0..3).map(|_| gap("unreadable_receipt", true)).collect();
        let result = evaluate(&v2("unknown", json!(gaps)), "demo");
        assert_eq!(result.gap_lines.len(), 3);
    }

    // L-5 / review blocking: current and non-current gaps share ONE
    // combined cap — non-current gaps can no longer bypass it and flood
    // the display. Current-affecting lines are shown first.
    #[test]
    fn current_and_non_current_gaps_share_one_combined_cap() {
        // 2 current + 3 non-current = 5 total → 3 shown + "+2 more".
        let mut gaps = vec![gap("unreadable_journal", true), gap("unreadable_run", true)];
        for i in 0..3 {
            let mut g = gap("unreadable_receipt", false);
            g["record"] = json!(format!("non-current-{i}.json"));
            gaps.push(g);
        }
        let result = evaluate(&v2("proven", json!(gaps)), "demo");
        assert!(result.proof_unavailable); // current-affecting gaps present
        assert_eq!(result.gap_lines.len(), 4); // 3 + "+2 more"
        assert_eq!(result.gap_lines[3], "+2 more");
        // Current-affecting lines come first.
        assert!(result.gap_lines[0].contains("unreadable_journal"));
        assert!(result.gap_lines[1].contains("unreadable_run"));
        // The third slot goes to a non-current gap.
        assert!(result.gap_lines[2].contains("unreadable_receipt"));

        // Only non-current gaps: still capped at 3 + "+N more".
        let gaps: Vec<Value> = (0..5)
            .map(|i| {
                let mut g = gap("evaluation_error", false);
                g["record"] = json!(format!("nc-{i}.json"));
                g
            })
            .collect();
        let result = evaluate(&v2("proven", json!(gaps)), "demo");
        assert!(!result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 4);
        assert_eq!(result.gap_lines[3], "+2 more");
    }

    // L-5/X-6 / review look: absolute paths hidden behind quotes or
    // key=value prefixes are still reduced to their basename.
    #[test]
    fn quoted_and_key_value_prefixed_paths_are_reduced_to_basename() {
        for (token, expected) in [
            ("\"/Users/yair/secret/path\"", "path"),
            ("'/etc/passwd'", "passwd"),
            ("path=/Users/yair/secret", "secret"),
            // Review look: a value containing '=' must not leave the
            // absolute path intact (rsplit_once made the key hold a path).
            ("path=/Users/yair/private/file=1", "file=1"),
            // Review look: nested key= prefixes are stripped repeatedly.
            ("option=path=/Users/yair/private/file", "file"),
            ("`/foo/bar`", "bar"),
            ("(/a/b/c)", "c"),
            // Non-path tokens pass through unchanged.
            ("plain", "plain"),
            ("key=value", "key=value"),
            ("relative/path", "relative/path"),
        ] {
            assert_eq!(
                basename_of(token).unwrap_or(token),
                expected,
                "token: {token:?}"
            );
        }
        // A path segment containing '=' is not mangled by the key=value
        // stripping.
        assert_eq!(basename_of("/foo/bar=baz"), Some("bar=baz"));
        // scrub_message applies the same reduction inside sentences;
        // wrappers (quotes, key= prefixes) are stripped with the path.
        assert_eq!(
            scrub_message("read \"/Users/yair/secret\" and path=/etc/passwd now"),
            "read secret and passwd now"
        );
    }

    // L-5/X-6: gap text never carries an absolute path or a terminal
    // control, even from a forged producer document (defense in depth).
    #[test]
    fn gap_text_scrubs_controls_and_absolute_paths() {
        let mut g = gap("unreadable_journal", true);
        g["run"] = json!("/Users/yair/projects/leon/.git/sykli/runs/abc123");
        g["record"] = json!("/etc/passwd");
        g["message"] = json!("read /Users/yair/secret/path failed\u{1b}[31m\u{7}");
        g["code"] = json!("unreadable_\u{1b}journal");
        let result = evaluate(&v2("unknown", json!([g])), "demo");
        assert!(result.proof_unavailable);
        let line = &result.gap_lines[0];
        assert!(!line.contains("/Users/"), "{line}");
        assert!(!line.contains("/etc/"), "{line}");
        assert!(!line.contains('\u{1b}'), "{line}");
        assert!(!line.contains('\u{7}'), "{line}");
        // The basenames survive as the safe identifiers.
        assert!(line.contains("abc123"), "{line}");
        assert!(line.contains("passwd"), "{line}");
        assert!(line.contains("unreadable_journal"), "{line}");
    }

    // L-5: a gap entry with missing fields still produces a said line,
    // never a panic or a silently dropped gap.
    #[test]
    fn sparse_gap_entries_still_say_something() {
        // An empty gap entry still produces a said line — in gap_lines,
        // since all gaps share the one capped list — never a silent drop.
        let result = evaluate(&v2("proven", json!([json!({})])), "demo");
        assert!(!result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 1);
        assert!(
            result.gap_lines[0].contains("unknown"),
            "{:?}",
            result.gap_lines
        );
        // A gap with affects_current:true but no other fields still
        // produces a gap line with the default identifiers.
        let result = evaluate(
            &v2("proven", json!([json!({"affects_current": true})])),
            "demo",
        );
        assert!(result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 1);
        // A gap with only a code and affects_current.
        let result = evaluate(
            &v2(
                "proven",
                json!([json!({"code": "unreadable_run", "affects_current": true})]),
            ),
            "demo",
        );
        assert!(result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 1);
        assert!(result.gap_lines[0].contains("unreadable_run"));
        // An empty message still produces a line (no trailing ": ").
        let result = evaluate(
            &v2(
                "proven",
                json!([
                    json!({"code": "evaluation_error", "affects_current": true, "message": ""})
                ]),
            ),
            "demo",
        );
        assert!(result.proof_unavailable);
        assert_eq!(result.gap_lines.len(), 1);
        assert!(
            !result.gap_lines[0].ends_with(": "),
            "{:?}",
            result.gap_lines
        );
    }

    // v1 `unreadable_runs` is historical context, surfaced as a warning,
    // never as a current-affecting gap (v1 refuses those at the producer).
    #[test]
    fn v1_unreadable_runs_are_historical_warnings() {
        let mut doc = v1("passed");
        doc["unreadable_runs"] = json!([
            {"run": "abc", "error": "garbage"},
            {"run": "def", "error": "more garbage"}
        ]);
        let result = evaluate(&doc, "demo");
        assert!(!result.proof_unavailable);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("2 unreadable run(s)"));
        assert!(result.warnings[0].contains("historical"));
    }

    // A v2 document with no evidence_gaps key reads as no gaps — but a
    // missing verdict is a said gap, never an empty success (L-2).
    #[test]
    fn missing_fields_are_said_gaps_never_empty_success() {
        let mut doc = v2("proven", json!([]));
        doc.as_object_mut().unwrap().remove("evidence_gaps");
        let result = evaluate(&doc, "demo");
        assert!(!result.proof_unavailable);
        let mut doc = v2("proven", json!([]));
        doc.as_object_mut().unwrap().remove("verdict");
        let result = evaluate(&doc, "demo");
        assert!(result.proof_unavailable);
        assert!(result.warnings.iter().any(|w| w.contains("verdict")));
    }

    // The scrub/safe-identifier helpers pin the L-5 spelling rules directly.
    #[test]
    fn scrub_and_safe_identifier_pin_the_spelling_rules() {
        assert_eq!(scrub("a\u{1b}[31mb\u{7}c"), "a[31mbc");
        assert_eq!(
            scrub("line one\nline two\tindented"),
            "line one\nline two\tindented"
        );
        assert_eq!(safe_identifier("plain"), "plain");
        assert_eq!(safe_identifier("/a/b/c"), "c");
        assert_eq!(safe_identifier("/"), "?");
        assert_eq!(safe_identifier("relative/path"), "relative/path");
        assert_eq!(safe_identifier("/a/b/\u{1b}"), "b");
        // Review look: embedded newlines collapse to single spaces.
        assert_eq!(safe_identifier("line1\nline2"), "line1 line2");
        assert_eq!(safe_identifier("a\tb"), "a b");
        assert_eq!(basename_of("not-a-path"), None);
        assert_eq!(basename_of("/a/b/c.txt"), Some("c.txt"));
        assert_eq!(basename_of("/a/b/"), Some("b"));
        // scrub_message reduces path tokens inside a sentence but keeps
        // relative paths and line structure.
        assert_eq!(
            scrub_message("read /Users/yair/secret/path failed"),
            "read path failed"
        );
        assert_eq!(
            scrub_message("records/00000000000000000001.json: expected value"),
            "records/00000000000000000001.json: expected value"
        );
        // Newlines collapse to single spaces (review look: preserved
        // newlines let one gap occupy many display lines).
        assert_eq!(scrub_message("a\nb"), "a b");
        assert_eq!(scrub_message("line1\nline2\nline3"), "line1 line2 line3");
    }
}
