use super::event::{Event, Link, link, parent};
use super::store::{self, Sources};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;

// The vendored sdlc.v1 vectors, compiled so their own tests run in Leon's
// gate (register E-27; owner answer OQ-6: Leon vendors sdlc.v1 like the
// other four tools). rustfmt must not descend into the vendored file: its
// bytes are pinned by vendor/sdlc.v1.contract and checked by
// scripts/vendor-sdlc-contract.sh --check.
#[rustfmt::skip]
#[path = "../vendor/sdlc.v1/vectors.rs"]
mod vectors;

fn event(id: &str, source: &str, kind: &str, data: Value) -> Value {
    json!({"id":id,"source":source,"type":kind,"data":data,
        "timestamp":"2026-01-03T19:23:00+02:00","severity":"info",
        "schema_id":format!("sdlc.{kind}"),"schema_version":"1",
        "correlation_keys":["101-2"]})
}

pub(crate) fn chain() -> Vec<Event> {
    let commit = "e".repeat(40);
    let run = "b".repeat(64);
    let start = event(
        "work-101-2",
        "toimija",
        "work.started",
        json!({"session":"101-2","program":"demo"}),
    );
    let mut check = event(
        &"a".repeat(64),
        "sykli",
        "check.finished",
        json!({"tree":"d".repeat(40),"run":run,"commit":null,"outcome":"failed","dirty":true}),
    );
    check["causation_id"] = start["id"].clone();
    let mut trace = event(
        &format!("demo-one-{commit}"),
        "vessa",
        "session.traced",
        json!({"agent":"demo","session":"one","operation":"101-2","run":run,"commit":commit}),
    );
    trace["causation_id"] = check["id"].clone();
    trace["correlation_keys"] = json!(["101-2", "one"]);
    [start, check, trace]
        .iter()
        .map(|v| Event::parse("alpha", false, v).unwrap())
        .collect()
}

#[test]
fn an_explicit_parent_identifies_an_opaque_key_among_other_correlations() {
    let mut launch = event(
        "work-op",
        "toimija",
        "work.started",
        json!({"session":"op"}),
    );
    launch["correlation_keys"] = json!(["op"]);
    let mut check = event(
        &"a".repeat(64),
        "sykli",
        "check.finished",
        json!({"tree":"b".repeat(40),"run":null,"commit":null,"dirty":true,"outcome":"failed"}),
    );
    check["causation_id"] = json!("work-op");
    check["correlation_keys"] = json!(["extra", "op"]);
    let events = [launch, check].map(|v| Event::parse("demo", false, &v).unwrap());
    assert_eq!(
        link(&events[0], &events[1], &events, true),
        Some(Link::Child)
    );
}

#[test]
fn shared_work_reaches_another_checkout_without_becoming_a_parent() {
    let id = "wid.0123456789abcdef0123456789abcdef";
    let mut launch = event(
        "work-101-2",
        "toimija",
        "work.started",
        json!({"session":"101-2"}),
    );
    launch["correlation_keys"] = json!(["101-2", id]);
    let a = Event::parse("alpha", false, &launch).unwrap();
    let mut review = event(
        "review-1",
        "sykli",
        "review.verdict",
        json!({"commit":"c".repeat(40),"tree":"a".repeat(40),"base":"b".repeat(40),"verdict":"fine"}),
    );
    review["correlation_keys"] = json!([id]);
    let b = Event::parse("beta", false, &review).unwrap();
    assert_eq!(link(&a, &b, &[], true), Some(Link::Shared("SHARED WORK")));
    assert!(b.operation.is_empty());
    review["correlation_keys"] = json!([id, "wid.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]);
    assert!(Event::parse("beta", false, &review).is_none());
}

#[test]
fn retry_and_duplicate_are_different() {
    let mut records = chain();
    let edges = |r: &[Event]| link(&r[1], &r[2], r, true);
    assert_eq!(
        link(&records[1], &records[0], &records, true),
        Some(Link::Parent)
    );
    assert_eq!(edges(&records), Some(Link::Child));
    assert!(records[1].problem());
    assert_eq!(records[1].commit, "");
    let retry = Event {
        id: "c".repeat(64),
        run: "d".repeat(64),
        status: "passed".into(),
        ..records[1].clone()
    };
    records.push(retry);
    assert_eq!(edges(&records), Some(Link::Child));
    assert_eq!(
        link(&records[3], &records[2], &records, true),
        Some(Link::Shared("SAME WORK"))
    );
    records[3].run = records[1].run.clone();
    assert_eq!(edges(&records), Some(Link::Shared("SAME WORK")));
    records[3].repo = "other".into();
    assert_eq!(edges(&records), Some(Link::Child));
    assert_eq!(link(&records[3], &records[1], &records, true), None);
    assert_eq!(
        link(&records[1], &records[2], &records, false),
        Some(Link::Shared("SAME WORK"))
    );
    records.remove(0);
    assert_ne!(
        link(&records[0], &records[1], &records, true),
        Some(Link::Child)
    );
}

#[test]
fn subject_is_not_a_cause() {
    let data = json!({"id":"item","kind":"decision","scope":"mine","title":"excluded words"});
    let mut proposed = event("p", "ohjaa", "knowledge.proposed", data.clone());
    proposed["correlation_keys"] = json!(["mine-item"]);
    assert!(Event::parse("repo", false, &proposed).is_none());
    let mut accepted = event("a", "ohjaa", "knowledge.accepted", data);
    accepted["correlation_keys"] = proposed["correlation_keys"].clone();
    let parse = |v: &Value| Event::parse("home", true, v).unwrap();
    let mut events = vec![parse(&proposed), parse(&accepted)];
    assert!(!format!("{events:?}").contains("excluded words"));
    assert_eq!(
        link(&events[0], &events[1], &events, true),
        Some(Link::Shared("SAME TOPIC"))
    );
    accepted["causation_id"] = "p".into();
    events[1] = parse(&accepted);
    assert_eq!(
        link(&events[0], &events[1], &events, true),
        Some(Link::Child)
    );
    accepted["schema_version"] = "2".into();
    assert!(Event::parse("home", true, &accepted).is_none());
}

#[test]
fn no_forged_producer_or_dirty_commit() {
    let mut v = event(
        &"c".repeat(64),
        "sykli",
        "check.finished",
        json!({"dirty":true,"tree":"d".repeat(40),
        "run":null,"commit":"e".repeat(40),"outcome":"passed"}),
    );
    assert!(Event::parse("r", false, &v).is_none());
    v["data"]["commit"] = Value::Null;
    assert!(Event::parse("r", false, &v).is_some());
    v["source"] = "vessa".into();
    assert!(Event::parse("r", false, &v).is_none());
    v["source"] = "sykli".into();
    v["data"]["outcome"] = "ok".into();
    assert!(Event::parse("r", false, &v).is_none());
}

#[test]
fn trace_with_uncorrelated_operation_is_partial() {
    let commit = "b".repeat(40);
    let mut trace = event(
        &format!("demo-one-{commit}"),
        "vessa",
        "session.traced",
        json!({"agent":"demo","session":"one","operation":"101-2","commit":commit}),
    );
    trace["correlation_keys"] = json!(["one"]);
    let e = Event::parse("demo", false, &trace).unwrap();
    assert!(e.operation.is_empty());
    let snapshot = store::Snapshot {
        events: vec![e],
        ..Default::default()
    };
    assert!(!snapshot.warnings(None).is_empty());
}

pub(crate) fn fixture_git(dir: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    // A hook can pass its repository and live index to the test process.
    command
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    command
}

#[test]
fn retry_missing_titles_even_when_the_events_stay_the_same() {
    let data = store::Snapshot {
        events: chain(),
        ..Default::default()
    };
    assert!(data.can_reuse_titles(&data.events, std::time::Duration::from_secs(2)));
    assert!(!data.can_reuse_titles(&data.events, std::time::Duration::from_secs(30)));
}

#[test]
fn commit_titles_come_from_the_named_checkout_and_never_enter_sqlite() {
    let dir = std::env::temp_dir().join(format!(
        "leon-git-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = fixture_git(&dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&[
        "commit",
        "--allow-empty",
        "-m",
        "Name the change",
        "-m",
        "Private body",
    ]);
    let commit = git(&["rev-parse", "HEAD"]);
    let mut snapshot = store::Snapshot {
        events: vec![Event {
            repo: "demo".into(),
            commit,
            ..Default::default()
        }],
        ..Default::default()
    };
    snapshot.subjects =
        crate::context::Subjects::read(&[("demo".into(), dir.clone())], &snapshot.events);
    let mut db = store::open(&dir).unwrap();
    store::sync(&mut db, &mut snapshot).unwrap();
    let event = &snapshot.events[0];
    assert_eq!(snapshot.subjects.get(event), Some("Name the change"));
    assert_eq!(
        snapshot.subjects.get(&Event {
            repo: "other".into(),
            ..event.clone()
        }),
        None
    );
    drop(db);
    let subject = b"Name the change";
    assert!(
        !fs::read(dir.join("events.sqlite3"))
            .unwrap()
            .windows(subject.len())
            .any(|p| p == subject)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn index_tracks_retention_deduplicates_and_keeps_good_rows() {
    let dir = std::env::temp_dir().join(format!(
        "leon-test-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    assert!(
        fixture_git(&dir)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let events = dir.join(".git/false/occurrences");
    fs::create_dir_all(&events).unwrap();
    let mut db = store::open(&dir).unwrap();
    assert!(
        fixture_git(&dir)
            .args(["worktree", "add", "--orphan", "-b", "other", "-q", "linked"])
            .status()
            .unwrap()
            .success()
    );
    let sources = Sources::new(vec![dir.clone(), dir.join("linked")], dir.join("none"));
    let file = events.join("work-101-2.json");
    let v = event(
        "work-101-2",
        "toimija",
        "work.started",
        json!({"session":"101-2","program":"demo","body":"not retained"}),
    );
    fs::write(&file, v.to_string()).unwrap();
    let mut snapshot = sources.read();
    assert_eq!(snapshot.repos.len(), 2);
    assert_eq!(snapshot.events.len(), 1);
    assert!(snapshot.gaps.is_empty());
    assert_eq!(
        snapshot.events[0].at.to_rfc3339(),
        "2026-01-03T17:23:00+00:00"
    );
    store::sync(&mut db, &mut snapshot).unwrap();
    let changes = db.total_changes();
    store::sync(&mut db, &mut snapshot).unwrap();
    assert_eq!(db.total_changes(), changes);
    std::os::unix::fs::symlink(&file, events.join("bad.json")).unwrap();
    fs::write(events.join("missing.json"), b"{").unwrap();
    let partial = sources.read();
    assert!(!partial.gaps.is_empty());
    assert_eq!(partial.events.len(), 1);
    fs::remove_file(file).unwrap();
    let mut next = sources.read();
    store::sync(&mut db, &mut next).unwrap();
    assert!(next.events.is_empty());
    assert!(next.incomplete.contains(&next.repos[0]));
    assert!(!crate::partial_counts(next.events.len()).contains('0'));
    assert!(crate::partial_counts(partial.events.len()).contains("at least 1"));
    assert_eq!(
        db.query_row("SELECT count(*) FROM event", [], |row| row
            .get::<_, usize>(0))
            .unwrap(),
        0
    );
    drop(db);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_shared_work_key_is_context_not_a_causal_edge() {
    let id = "wid.0123456789abcdef0123456789abcdef";
    let a = Event {
        repo: "alpha".into(),
        id: "a1".into(),
        work: id.into(),
        kind: "check.finished".into(),
        status: "passed".into(),
        commit: "a".repeat(40),
        tree: "b".repeat(40),
        operation: "op-a".into(),
        ..Default::default()
    };
    let b = Event {
        repo: "alpha".into(),
        id: "b2".into(),
        work: id.into(),
        kind: "review.verdict".into(),
        status: "fine".into(),
        commit: "c".repeat(40),
        tree: "d".repeat(40),
        operation: "op-b".into(),
        ..Default::default()
    };
    let events = vec![a.clone(), b.clone()];
    for complete in [true, false] {
        assert_eq!(
            link(&a, &b, &events, complete),
            Some(Link::Shared("SHARED WORK"))
        );
        assert_eq!(
            link(&b, &a, &events, complete),
            Some(Link::Shared("SHARED WORK"))
        );
    }
    assert!(parent(&a, &events).is_none());
    assert!(parent(&b, &events).is_none());
    // Context alone also raises no "link unavailable" gap.
    let snapshot = store::Snapshot {
        events,
        ..Default::default()
    };
    assert!(snapshot.warnings(None).is_empty());
}

#[test]
fn unsupported_schema_version_is_a_visible_gap_not_silent_loss() {
    let dir = std::env::temp_dir().join(format!(
        "leon-test-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    let occurrences = dir.join("false/occurrences");
    fs::create_dir_all(&occurrences).unwrap();
    let valid = event(
        "work-101-2",
        "toimija",
        "work.started",
        json!({"session":"101-2","program":"demo"}),
    );
    fs::write(occurrences.join("work-101-2.json"), valid.to_string()).unwrap();
    // The only defect in this record is the unsupported schema_version.
    let mut unsupported = event(
        "work-202-4",
        "toimija",
        "work.started",
        json!({"session":"202-4","program":"demo"}),
    );
    unsupported["correlation_keys"] = json!(["202-4"]);
    unsupported["schema_version"] = json!("2");
    fs::write(occurrences.join("work-202-4.json"), unsupported.to_string()).unwrap();
    let mut events = vec![];
    let mut gaps = vec![];
    crate::raw::scan(&mut events, &mut gaps, "demo", &dir, false);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, "work-101-2");
    assert_eq!(gaps, ["demo: 1 unreadable or invalid event(s)"]);
    let mut snapshot = store::Snapshot::default();
    snapshot.scan("demo", &dir, false);
    assert_eq!(snapshot.events.len(), 1);
    assert!(snapshot.incomplete.contains("demo"));
    assert_eq!(
        snapshot.warnings(None),
        ["demo: 1 unreadable or invalid event(s)"]
    );
    fs::remove_dir_all(dir).unwrap();
}

fn dictionary() -> Value {
    serde_json::from_str(include_str!("../vendor/sdlc.v1/sdlc.v1.json"))
        .expect("the vendored dictionary parses")
}

fn declared(dictionary: &Value) -> BTreeSet<(String, String)> {
    dictionary["events"]
        .as_object()
        .expect("events object")
        .iter()
        .flat_map(|(source, kinds)| {
            kinds
                .as_array()
                .expect("kind list")
                .iter()
                .map(move |kind| (source.clone(), kind.as_str().expect("kind name").to_owned()))
        })
        .collect()
}

// The envelope Leon must accept for one declared (source, kind) pair,
// carrying the vendored vectors' valid payload for that kind.
fn declared_envelope(source: &str, kind: &str) -> Value {
    let data = vectors::valid_payload(kind).expect("valid payload");
    match kind {
        "work.started" => {
            let session = data["session"].as_str().expect("session").to_owned();
            let mut v = event(&format!("work-{session}"), source, kind, data);
            v["correlation_keys"] = json!([session]);
            v
        }
        "check.finished" => {
            let mut v = event(&"f".repeat(64), source, kind, data);
            v["correlation_keys"] = json!([]);
            v
        }
        "review.verdict" => {
            let mut v = event("review-1", source, kind, data);
            v["correlation_keys"] = json!([]);
            v
        }
        "land.merged" => {
            let mut v = event("land-1", source, kind, data);
            v["correlation_keys"] = json!([]);
            v
        }
        "session.traced" => {
            let agent = data["agent"].as_str().expect("agent").to_owned();
            let session = data["session"].as_str().expect("session").to_owned();
            let commit = data["commit"].as_str().expect("commit").to_owned();
            let mut v = event(&format!("{agent}-{session}-{commit}"), source, kind, data);
            v["correlation_keys"] = json!([session]);
            v
        }
        "knowledge.proposed" | "knowledge.accepted" => {
            let topic = format!(
                "{}-{}",
                data["scope"].as_str().expect("scope"),
                data["id"].as_str().expect("id")
            );
            let mut v = event("k1", source, kind, data);
            v["correlation_keys"] = json!([topic]);
            v
        }
        other => panic!(
            "no envelope construction for declared kind {other}; extend Leon's read deliberately"
        ),
    }
}

#[test]
fn vendored_dictionary_declares_exactly_the_event_kinds_leon_reads() {
    let read: BTreeSet<(String, String)> = [
        ("toimija", "work.started"),
        ("sykli", "check.finished"),
        ("sykli", "review.verdict"),
        ("sykli", "land.merged"),
        ("vessa", "session.traced"),
        ("ohjaa", "knowledge.proposed"),
        ("ohjaa", "knowledge.accepted"),
    ]
    .into_iter()
    .map(|(source, kind)| (source.to_owned(), kind.to_owned()))
    .collect();
    assert_eq!(declared(&dictionary()), read);
}

#[test]
fn declared_kinds_parse_with_their_valid_payload_and_undeclared_pairs_are_refused() {
    for (source, kind) in declared(&dictionary()) {
        let v = declared_envelope(&source, &kind);
        assert!(
            Event::parse("repo", source == "ohjaa", &v).is_some(),
            "{source} {kind} must parse"
        );
    }
    // A well-formed envelope from a producer the dictionary does not
    // declare for that kind is not Leon's to read. The probe kinds are all
    // declared kinds with a wrong producer, plus one undeclared kind.
    for (source, kind) in [
        ("toimija", "check.finished"),
        ("sykli", "work.started"),
        ("vessa", "knowledge.proposed"),
        ("ohjaa", "work.started"),
        ("leon", "work.started"),
    ] {
        let v = declared_envelope(source, kind);
        assert!(
            Event::parse("repo", source == "ohjaa", &v).is_none(),
            "{source} {kind} must be refused"
        );
    }
    let v = event("x1", "sykli", "foo.bar", json!({}));
    assert!(
        Event::parse("repo", false, &v).is_none(),
        "undeclared kind must be refused"
    );
}

#[test]
fn envelope_reads_match_the_vendored_false_protocol_definition() {
    // Register E-28: Leon keeps no src/occurrence/protocol.rs copy like the
    // four tools; its envelope checks are inline in src/raw.rs. The upstream
    // definition they follow is vendored and pinned
    // (vendor/false-protocol.contract, scripts/vendor-false-protocol.sh).
    // This test fails when a re-vendored definition no longer carries what
    // the read assumes; it checks field presence, not semantics.
    let event = include_str!("../vendor/false-protocol/src/occurrence/event.rs");
    let types = include_str!("../vendor/false-protocol/src/occurrence/types.rs");
    let store = include_str!("../vendor/false-protocol/src/occurrence/store.rs");
    let time = include_str!("../vendor/false-protocol/src/occurrence/time.rs");
    for field in [
        "id",
        "timestamp",
        "source",
        "severity",
        "correlation_keys",
        "causation_id",
        "enrichment_state",
        "data",
        "schema_id",
        "schema_version",
    ] {
        assert!(
            event.contains(&format!("pub {field}:")),
            "envelope field {field}"
        );
    }
    assert!(event.contains("rename = \"type\""), "wire name type");
    // The severity tokens src/raw.rs accepts are the pinned enum's
    // snake_case variants, and only raw enrichment is read.
    assert!(types.contains("rename_all = \"snake_case\""));
    for variant in ["Debug", "Info", "Warning", "Error", "Critical"] {
        assert!(types.contains(&format!("{variant},")), "severity {variant}");
    }
    assert!(
        types.contains("enum EnrichmentState") && types.contains("Raw,"),
        "enrichment state raw"
    );
    // The store layout src/raw.rs scans is the pinned {id}.json naming, and
    // timestamps are RFC 3339 there, as chrono parses them here.
    assert!(
        store.contains("format!(\"{}.json\", occurrence.id)"),
        "store file naming"
    );
    assert!(time.contains("rfc3339"), "RFC 3339 validation");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_desktop_installer_preserves_the_matching_app_id_and_icons() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let desktop = fs::read_to_string(root.join("packaging/leon.desktop")).unwrap();
    for line in [
        "Type=Application",
        "Exec=leon",
        "TryExec=leon",
        "Icon=leon",
        "StartupWMClass=leon",
    ] {
        assert!(
            desktop.lines().any(|candidate| candidate == line),
            "missing desktop entry: {line}"
        );
    }
    let ui = fs::read_to_string(root.join("src/ui.rs")).unwrap();
    assert!(ui.contains("app_id: Some(\"leon\".into())"));
    assert!(ui.contains("include_bytes!(\"../packaging/icons/leon-64.png\")"));
    assert!(ui.contains(".child(app_icon(22.))"));

    let prefix = std::env::temp_dir().join(format!(
        "leon-desktop-test-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    fs::create_dir(&prefix).unwrap();
    let installed = std::process::Command::new("sh")
        .arg(root.join("packaging/install-desktop.sh"))
        .env("PREFIX", &prefix)
        .env("HOME", &prefix)
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&installed.stdout),
        String::from_utf8_lossy(&installed.stderr)
    );
    let expected = desktop.replacen(
        "Icon=leon",
        &format!(
            "Icon={}/share/icons/hicolor/256x256/apps/leon.png",
            prefix.display()
        ),
        1,
    );
    assert_eq!(
        fs::read_to_string(prefix.join("share/applications/leon.desktop")).unwrap(),
        expected
    );

    for size in [16_u32, 32, 48, 64, 128, 256, 512] {
        let source = fs::read(root.join(format!("packaging/icons/leon-{size}.png"))).unwrap();
        assert!(source.len() > 24);
        assert_eq!(&source[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&source[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(source[16..20].try_into().unwrap()), size);
        assert_eq!(u32::from_be_bytes(source[20..24].try_into().unwrap()), size);
        let installed =
            fs::read(prefix.join(format!("share/icons/hicolor/{size}x{size}/apps/leon.png")))
                .unwrap();
        assert_eq!(installed, source);
    }
    fs::remove_dir_all(prefix).unwrap();
}
