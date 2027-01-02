//! Filesystem triggers and bounded debouncing for live refreshes.
//!
//! Notifications are only a hint to reread the authoritative local records.
//! Slow fallback scans remain necessary because operating systems can drop them.

use crate::store::{self, Sources};
use notify::{
    EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{AccessKind, AccessMode},
};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct WatchTarget {
    path: PathBuf,
    recursive: RecursiveMode,
}

/// Return metadata for the object a watch follows, not for the final symlink
/// itself. Dangling links stay unwatched until a later target scan resolves them.
fn target_metadata(path: &Path) -> Option<fs::Metadata> {
    fs::metadata(path).ok()
}

fn directory(targets: &mut Vec<WatchTarget>, path: PathBuf, recursive: RecursiveMode) {
    if target_metadata(&path).is_some_and(|meta| meta.is_dir()) {
        targets.push(WatchTarget { path, recursive });
    }
}

fn file(targets: &mut Vec<WatchTarget>, path: PathBuf) {
    if target_metadata(&path).is_some_and(|meta| meta.is_file()) {
        targets.push(WatchTarget {
            path,
            recursive: RecursiveMode::NonRecursive,
        });
    }
}

/// Watch one consumed file or metadata directory without subscribing to every
/// sibling in its parent. New entries are picked up by the fallback reconcile.
fn entry(targets: &mut Vec<WatchTarget>, path: PathBuf) {
    if target_metadata(&path).is_some() {
        targets.push(WatchTarget {
            path,
            recursive: RecursiveMode::NonRecursive,
        });
    }
}

/// Resolve the exact paths passed to notify before changing any watch. The
/// same canonical spelling can then be used for watch and unwatch on every
/// backend, and aliases of one target collapse to one registration.
fn desired(
    targets: Vec<WatchTarget>,
    warnings: &mut Vec<String>,
) -> Option<BTreeMap<PathBuf, RecursiveMode>> {
    let mut desired = BTreeMap::new();
    for WatchTarget { path, recursive } in targets {
        let canonical = match fs::canonicalize(&path) {
            Ok(canonical) => canonical,
            Err(error) => {
                warnings.push(format!("Cannot resolve {}: {error}", path.display()));
                return None;
            }
        };
        desired
            .entry(canonical)
            .and_modify(|current| {
                if recursive == RecursiveMode::Recursive {
                    *current = recursive;
                }
            })
            .or_insert(recursive);
    }
    Some(desired)
}

fn should_notify(event: &notify::Event) -> bool {
    if event.need_rescan() {
        return true;
    }
    matches!(
        event.kind,
        EventKind::Any
            | EventKind::Create(_)
            | EventKind::Modify(_)
            | EventKind::Remove(_)
            | EventKind::Access(
                AccessKind::Open(AccessMode::Write) | AccessKind::Close(AccessMode::Write),
            )
    )
}

fn send_notification(pending: &AtomicBool, sender: &Sender<()>) {
    if !pending.swap(true, Ordering::SeqCst) {
        let _ = sender.send(());
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ActiveWatch {
    recursive: RecursiveMode,
    identity: Option<(u64, u64)>,
}

#[cfg(all(test, target_os = "linux"))]
#[derive(Debug)]
struct RecordedEvent {
    sequence: u64,
    event: notify::Event,
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    target_metadata(path).map(|metadata| (metadata.dev(), metadata.ino()))
}

trait WatchOperations {
    fn watch(&mut self, path: &Path, recursive: RecursiveMode) -> notify::Result<()>;
    fn unwatch(&mut self, path: &Path) -> notify::Result<()>;
}

impl WatchOperations for RecommendedWatcher {
    fn watch(&mut self, path: &Path, recursive: RecursiveMode) -> notify::Result<()> {
        Watcher::watch(self, path, recursive)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        Watcher::unwatch(self, path)
    }
}

fn unwatch_confirms_removal(error: &notify::Error) -> bool {
    matches!(
        &error.kind,
        notify::ErrorKind::WatchNotFound | notify::ErrorKind::PathNotFound
    )
}

fn reconcile_watches<W: WatchOperations>(
    watcher: &mut W,
    targets: Vec<WatchTarget>,
    active: &mut BTreeMap<PathBuf, ActiveWatch>,
    warnings: &mut Vec<String>,
) {
    let Some(desired) = desired(targets, warnings) else {
        // Resolution failed before any mutation. Keep the old registrations
        // and bookkeeping so the next bounded reconcile can retry safely.
        return;
    };
    let mut wanted = BTreeMap::new();
    for (path, recursive) in desired {
        let Some(identity) = file_identity(&path) else {
            warnings.push(format!("Cannot identify {}", path.display()));
            return;
        };
        wanted.insert(
            path,
            ActiveWatch {
                recursive,
                identity: Some(identity),
            },
        );
    }
    // Removed paths and changed identity/recursion are both stale. Since the
    // keys are the canonical paths passed to notify, unwatch removes the old
    // target even after a logical symlink has been retargeted.
    let stale: Vec<PathBuf> = active
        .iter()
        .filter(|(path, current)| wanted.get(*path).copied() != Some(**current))
        .map(|(path, _)| PathBuf::clone(path))
        .collect();
    let mut cleanup_failed = false;
    for path in stale {
        match watcher.unwatch(&path) {
            Ok(()) => {
                active.remove(&path);
            }
            Err(error) if unwatch_confirms_removal(&error) => {
                // The kernel already removed this watch. Forget it so stale
                // bookkeeping cannot suppress a later rewatch of the path.
                active.remove(&path);
            }
            Err(error) => {
                warnings.push(format!("Cannot unwatch {}: {error}", path.display()));
                cleanup_failed = true;
            }
        }
    }
    if cleanup_failed {
        // Never add an old+new pair while removal is uncertain. Unrelated
        // additions wait for the next bounded reconcile as well.
        return;
    }
    for (path, next) in &wanted {
        if active.get(path) == Some(next) {
            continue;
        }
        match watcher.watch(path, next.recursive) {
            Ok(()) => {
                active.insert(PathBuf::clone(path), *next);
            }
            Err(error) => warnings.push(format!("Cannot watch {}: {error}", path.display())),
        }
    }
}

pub struct Watch {
    watcher: Option<RecommendedWatcher>,
    active: BTreeMap<PathBuf, ActiveWatch>,
    receiver: Receiver<()>,
    #[cfg(all(test, target_os = "linux"))]
    events: Receiver<RecordedEvent>,
    pending: Arc<AtomicBool>,
    warnings: Vec<String>,
}

impl Watch {
    pub fn new(targets: Vec<WatchTarget>) -> Self {
        let (sender, receiver) = mpsc::channel();
        #[cfg(all(test, target_os = "linux"))]
        let (event_sender, event_receiver) = mpsc::channel();
        let pending = Arc::new(AtomicBool::new(false));
        let callback_pending = pending.clone();
        #[cfg(all(test, target_os = "linux"))]
        let event_sequence = std::sync::atomic::AtomicU64::new(0);
        let mut warnings = Vec::new();
        let watcher =
            match notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                match result {
                    Ok(event) => {
                        if should_notify(&event) {
                            send_notification(&callback_pending, &sender);
                        }
                        #[cfg(all(test, target_os = "linux"))]
                        {
                            let sequence = event_sequence.fetch_add(1, Ordering::SeqCst) + 1;
                            let _ = event_sender.send(RecordedEvent { sequence, event });
                        }
                    }
                    Err(error) => {
                        eprintln!("leon: filesystem watcher: {error}");
                        send_notification(&callback_pending, &sender);
                    }
                }
            }) {
                Ok(watcher) => Some(watcher),
                Err(error) => {
                    warnings.push(format!("Filesystem watcher unavailable: {error}"));
                    None
                }
            };
        let mut watch = Self {
            watcher,
            active: BTreeMap::new(),
            receiver,
            #[cfg(all(test, target_os = "linux"))]
            events: event_receiver,
            pending,
            warnings,
        };
        if watch.watcher.is_some() {
            watch.reconcile(targets);
        }
        watch
    }

    /// Add newly appeared state directories and remove stale watches without
    /// replacing the channel, so notifications received during a read remain queued.
    pub fn reconcile(&mut self, targets: Vec<WatchTarget>) {
        if self.watcher.is_none() {
            return;
        }
        self.warnings.clear();
        reconcile_watches(
            self.watcher.as_mut().unwrap(),
            targets,
            &mut self.active,
            &mut self.warnings,
        );
    }

    /// Rearm before draining so an event arriving during the drain either is
    /// included in this read or leaves a new notification for the next one.
    /// Remember the flag too: its channel message may already have been drained.
    pub fn take(&self) -> bool {
        let mut received = self.pending.swap(false, Ordering::SeqCst);
        while self.receiver.try_recv().is_ok() {
            received = true;
        }
        received
    }

    #[cfg(test)]
    pub fn receiver(&self) -> &Receiver<()> {
        &self.receiver
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// Coalesce each burst into one read per delay window. Repeated notifications
/// never extend a pending deadline, and the fallback remains bounded.
/// The first call is due immediately.
pub struct Debounce {
    fallback: Duration,
    delay: Duration,
    last_run: Option<Instant>,
    pending_at: Option<Instant>,
}

impl Debounce {
    pub fn new(fallback: Duration, delay: Duration) -> Self {
        Self {
            fallback,
            delay,
            last_run: None,
            pending_at: None,
        }
    }

    pub fn mark(&mut self, now: Instant) {
        self.pending_at.get_or_insert(now + self.delay);
    }

    pub fn due(&self, now: Instant) -> bool {
        self.last_run
            .is_none_or(|last| now.saturating_duration_since(last) >= self.fallback)
            || self.pending_at.is_some_and(|deadline| now >= deadline)
    }

    pub fn complete(&mut self, now: Instant) {
        self.last_run = Some(now);
        self.pending_at = None;
    }
}

pub fn board_targets(sources: &Sources, workspace: Option<&Path>) -> Vec<WatchTarget> {
    let mut targets = Vec::new();
    for (_, checkout) in sources.checkouts() {
        entry(&mut targets, checkout.join(".git"));
        directory(
            &mut targets,
            checkout.join(".toimija"),
            RecursiveMode::NonRecursive,
        );
        directory(
            &mut targets,
            checkout.join(".toimija/sessions"),
            RecursiveMode::Recursive,
        );
    }
    for common in sources.common_roots() {
        entry(&mut targets, common.join("HEAD"));
        entry(&mut targets, common.join("packed-refs"));
        entry(&mut targets, common.join("config"));
        directory(&mut targets, common.join("refs"), RecursiveMode::Recursive);
        directory(
            &mut targets,
            common.join("worktrees"),
            RecursiveMode::Recursive,
        );
    }
    if let Some(root) = store::toimija_state_dir() {
        directory(
            &mut targets,
            root.join(".toimija"),
            RecursiveMode::NonRecursive,
        );
        directory(
            &mut targets,
            root.join(".toimija/sessions"),
            RecursiveMode::Recursive,
        );
    }
    if let Some(root) = workspace {
        directory(
            &mut targets,
            root.join(".toimija"),
            RecursiveMode::NonRecursive,
        );
        file(&mut targets, root.join(".toimija/workspace.yaml"));
    }
    targets
}

pub fn event_targets(sources: &Sources) -> Vec<WatchTarget> {
    let mut targets = Vec::new();
    for common in sources.common_roots() {
        entry(&mut targets, common.join("HEAD"));
        entry(&mut targets, common.join("packed-refs"));
        directory(
            &mut targets,
            common.join("false/occurrences"),
            RecursiveMode::NonRecursive,
        );
        directory(&mut targets, common.join("refs"), RecursiveMode::Recursive);
    }
    let knowledge = sources.knowledge_root();
    directory(
        &mut targets,
        knowledge.to_path_buf(),
        RecursiveMode::NonRecursive,
    );
    directory(
        &mut targets,
        knowledge.join("occurrences"),
        RecursiveMode::NonRecursive,
    );
    if let Some(root) = store::toimija_state_dir() {
        directory(
            &mut targets,
            root.join(".toimija"),
            RecursiveMode::NonRecursive,
        );
        directory(
            &mut targets,
            root.join(".toimija/work"),
            RecursiveMode::NonRecursive,
        );
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[derive(Debug, PartialEq)]
    enum FakeOperation {
        Watch(PathBuf, RecursiveMode),
        Unwatch(PathBuf),
    }

    #[derive(Default)]
    struct FakeWatcher {
        watch_result: Option<notify::Result<()>>,
        unwatch_result: Option<notify::Result<()>>,
        operations: Vec<FakeOperation>,
        unwatched: Vec<PathBuf>,
        watched: Vec<(PathBuf, RecursiveMode)>,
    }

    impl WatchOperations for FakeWatcher {
        fn watch(&mut self, path: &Path, recursive: RecursiveMode) -> notify::Result<()> {
            self.operations
                .push(FakeOperation::Watch(path.to_path_buf(), recursive));
            self.watched.push((path.to_path_buf(), recursive));
            self.watch_result.take().unwrap_or(Ok(()))
        }

        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            self.operations
                .push(FakeOperation::Unwatch(path.to_path_buf()));
            self.unwatched.push(path.to_path_buf());
            self.unwatch_result.take().unwrap_or(Ok(()))
        }
    }

    fn temp(name: &str) -> PathBuf {
        // Canonicalize the parent even before the leaf exists: macOS commonly
        // maps /var to /private/var, and active watch keys are canonical.
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "leon-refresh-{name}-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ))
    }

    fn target(path: &Path, recursive: RecursiveMode) -> WatchTarget {
        WatchTarget {
            path: path.to_path_buf(),
            recursive,
        }
    }

    #[cfg(target_os = "linux")]
    fn wait_for_recorded_event(
        watch: &Watch,
        description: &str,
        predicate: impl Fn(&RecordedEvent) -> bool,
    ) -> RecordedEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let now = Instant::now();
            assert!(now < deadline, "timed out waiting for {description}");
            let recorded = watch
                .events
                .recv_timeout(deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| panic!("failed waiting for {description}: {error}"));
            if predicate(&recorded) {
                return recorded;
            }
        }
    }

    #[test]
    fn debounce_coalesces_bursts_and_preserves_the_fallback() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut debounce = Debounce::new(Duration::from_secs(5), Duration::from_millis(100));
        assert!(debounce.due(start));
        debounce.complete(start);
        assert!(!debounce.due(start + second));

        debounce.mark(start + second);
        assert!(!debounce.due(start + second + Duration::from_millis(50)));
        debounce.mark(start + second + Duration::from_millis(60));
        assert!(!debounce.due(start + second + Duration::from_millis(90)));
        assert!(debounce.due(start + second + Duration::from_millis(100)));

        let completed = start + second + Duration::from_millis(100);
        debounce.complete(completed);
        debounce.mark(completed);
        assert!(!debounce.due(completed + Duration::from_millis(50)));
        assert!(debounce.due(completed + Duration::from_millis(100)));

        let completed = completed + Duration::from_millis(100);
        debounce.complete(completed);
        assert!(!debounce.due(completed + second));
        assert!(debounce.due(completed + Duration::from_secs(5)));
    }

    #[test]
    fn read_access_is_ignored_but_write_close_is_not() {
        use notify::event::ModifyKind;

        assert!(!should_notify(&notify::Event::new(EventKind::Access(
            AccessKind::Read,
        ))));
        assert!(!should_notify(&notify::Event::new(EventKind::Access(
            AccessKind::Open(AccessMode::Read),
        ))));
        assert!(should_notify(&notify::Event::new(EventKind::Access(
            AccessKind::Close(AccessMode::Write),
        ))));
        assert!(should_notify(&notify::Event::new(EventKind::Modify(
            ModifyKind::Any,
        ))));
    }

    #[test]
    fn notifications_coalesce_until_rearmed() {
        let (sender, receiver) = mpsc::channel();
        let pending = AtomicBool::new(false);
        for _ in 0..100 {
            send_notification(&pending, &sender);
        }
        assert_eq!(receiver.try_iter().count(), 1);

        pending.store(false, Ordering::SeqCst);
        send_notification(&pending, &sender);
        assert_eq!(receiver.try_iter().count(), 1);
    }

    #[test]
    fn take_honors_a_coalesced_notification_without_a_queued_message() {
        let (sender, receiver) = mpsc::channel();
        let pending = Arc::new(AtomicBool::new(false));
        send_notification(&pending, &sender);
        assert!(receiver.try_recv().is_ok());
        #[cfg(target_os = "linux")]
        let (_event_sender, events) = mpsc::channel();
        let watch = Watch {
            watcher: None,
            active: BTreeMap::new(),
            receiver,
            #[cfg(target_os = "linux")]
            events,
            pending,
            warnings: vec![],
        };

        assert!(watch.take());
        assert!(!watch.take());
    }

    fn assert_missing_unwatch_allows_rewatch(kind: notify::ErrorKind) {
        let root = temp("missing-unwatch");
        let path = root.join("state");
        fs::create_dir_all(&path).unwrap();
        let recursive = RecursiveMode::NonRecursive;
        let mut active = BTreeMap::new();
        active.insert(
            path.clone(),
            ActiveWatch {
                recursive,
                identity: file_identity(&path),
            },
        );
        let mut watcher = FakeWatcher {
            unwatch_result: Some(Err(notify::Error::new(kind))),
            ..FakeWatcher::default()
        };
        let mut warnings = Vec::new();

        reconcile_watches(&mut watcher, vec![], &mut active, &mut warnings);
        assert!(!active.contains_key(&path));
        assert_eq!(watcher.unwatched, vec![path.clone()]);
        assert!(warnings.is_empty(), "{warnings:?}");

        reconcile_watches(
            &mut watcher,
            vec![target(&path, recursive)],
            &mut active,
            &mut warnings,
        );
        assert_eq!(watcher.watched, vec![(path.clone(), recursive)]);
        assert!(active.contains_key(&path));
        assert!(warnings.is_empty(), "{warnings:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn watch_not_found_unwatch_allows_a_later_rewatch() {
        assert_missing_unwatch_allows_rewatch(notify::ErrorKind::WatchNotFound);
    }

    #[test]
    fn path_not_found_unwatch_allows_a_later_rewatch() {
        assert_missing_unwatch_allows_rewatch(notify::ErrorKind::PathNotFound);
    }

    #[test]
    fn watch_targets_exclude_broad_checkout_and_git_roots() {
        let root = temp("targets");
        fs::create_dir(&root).unwrap();
        let initialized = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(initialized.success());
        fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join(".git/packed-refs"), "").unwrap();
        fs::create_dir_all(root.join(".git/false/occurrences")).unwrap();
        fs::create_dir_all(root.join("knowledge/occurrences")).unwrap();
        let sources = Sources::new(vec![root.clone()], root.join("knowledge"));
        let common = root.join(".git");

        let board = board_targets(&sources, None);
        assert!(!board.iter().any(|target| target.path == root));
        assert!(board.iter().any(|target| target.path == common));
        assert!(
            board
                .iter()
                .any(|target| target.path == common.join("HEAD"))
        );
        assert!(
            board
                .iter()
                .any(|target| target.path == common.join("packed-refs"))
        );

        let events = event_targets(&sources);
        assert!(!events.iter().any(|target| target.path == root));
        assert!(!events.iter().any(|target| target.path == common));
        assert!(
            !events
                .iter()
                .any(|target| target.path == common.join("false"))
        );
        assert!(
            events
                .iter()
                .any(|target| target.path == common.join("HEAD"))
        );
        assert!(
            events
                .iter()
                .any(|target| target.path == common.join("packed-refs"))
        );
        assert!(
            events
                .iter()
                .any(|target| target.path == common.join("false/occurrences"))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_targets_follow_final_symlinks_and_exclude_dangling_links() {
        let root = temp("file-symlink");
        fs::create_dir(&root).unwrap();
        let actual = root.join("actual");
        fs::write(&actual, "contents\n").unwrap();
        let link = root.join("link");
        symlink(&actual, &link).unwrap();
        let dangling = root.join("dangling");
        symlink(root.join("missing"), &dangling).unwrap();
        fs::create_dir(root.join("directory")).unwrap();
        let directory_link = root.join("directory-link");
        symlink(root.join("directory"), &directory_link).unwrap();

        let mut targets = Vec::new();
        file(&mut targets, link.clone());
        file(&mut targets, dangling);
        file(&mut targets, directory_link);
        assert_eq!(targets.len(), 1, "{targets:?}");
        assert_eq!(targets[0].path, link);
        assert_eq!(targets[0].recursive, RecursiveMode::NonRecursive);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn directory_targets_follow_final_symlinks_and_exclude_dangling_links() {
        let root = temp("directory-symlink");
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("actual")).unwrap();
        let link = root.join("link");
        symlink(root.join("actual"), &link).unwrap();
        let dangling = root.join("dangling");
        symlink(root.join("missing"), &dangling).unwrap();
        fs::write(root.join("file"), "contents\n").unwrap();
        let file_link = root.join("file-link");
        symlink(root.join("file"), &file_link).unwrap();

        let mut targets = Vec::new();
        directory(&mut targets, link.clone(), RecursiveMode::Recursive);
        directory(&mut targets, dangling, RecursiveMode::NonRecursive);
        directory(&mut targets, file_link, RecursiveMode::NonRecursive);
        assert_eq!(targets.len(), 1, "{targets:?}");
        assert_eq!(targets[0].path, link);
        assert_eq!(targets[0].recursive, RecursiveMode::Recursive);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn entry_targets_exclude_dangling_symlinks() {
        let root = temp("entry-symlink");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("actual"), "contents\n").unwrap();
        let link = root.join("link");
        symlink(root.join("actual"), &link).unwrap();
        let dangling = root.join("dangling");
        symlink(root.join("missing"), &dangling).unwrap();

        let mut targets = Vec::new();
        entry(&mut targets, link.clone());
        entry(&mut targets, dangling);
        assert_eq!(targets.len(), 1, "{targets:?}");
        assert_eq!(targets[0].path, link);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn reconcile_follows_symlink_retargets_and_drops_dangling_links() {
        let root = temp("retarget-symlink");
        fs::create_dir(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::write(&first, "first\n").unwrap();
        fs::write(&second, "second\n").unwrap();
        let first_canonical = first.canonicalize().unwrap();
        let second_canonical = second.canonicalize().unwrap();
        let link = root.join("link");
        symlink(&first, &link).unwrap();
        let mut targets = Vec::new();
        file(&mut targets, link.clone());
        assert_eq!(targets.len(), 1, "{targets:?}");

        let mut watcher = FakeWatcher::default();
        let mut active = BTreeMap::new();
        let mut warnings = Vec::new();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(
            watcher.operations,
            [FakeOperation::Watch(
                first_canonical.clone(),
                RecursiveMode::NonRecursive
            )]
        );
        assert_eq!(active[&first_canonical].identity, file_identity(&first));

        let next = root.join("link.new");
        symlink(&second, &next).unwrap();
        fs::rename(&next, &link).unwrap();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(
            watcher.operations,
            [
                FakeOperation::Watch(first_canonical.clone(), RecursiveMode::NonRecursive),
                FakeOperation::Unwatch(first_canonical.clone()),
                FakeOperation::Watch(second_canonical.clone(), RecursiveMode::NonRecursive),
            ]
        );
        assert!(!active.contains_key(&first_canonical));
        assert_eq!(active[&second_canonical].identity, file_identity(&second));

        let settled = watcher.operations.len();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(
            watcher.operations.len(),
            settled,
            "unchanged target rewatched"
        );

        symlink(root.join("missing"), &next).unwrap();
        fs::rename(&next, &link).unwrap();
        let mut dangling_targets = Vec::new();
        file(&mut dangling_targets, link.clone());
        assert!(dangling_targets.is_empty());
        reconcile_watches(&mut watcher, dangling_targets, &mut active, &mut warnings);
        assert!(active.is_empty());
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Unwatch(second_canonical.clone()))
        );

        symlink(&first, &next).unwrap();
        fs::rename(&next, &link).unwrap();
        let mut recovered_targets = Vec::new();
        file(&mut recovered_targets, link.clone());
        reconcile_watches(&mut watcher, recovered_targets, &mut active, &mut warnings);
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Watch(
                first_canonical.clone(),
                RecursiveMode::NonRecursive
            ))
        );
        assert_eq!(active[&first_canonical].identity, file_identity(&first));
        assert!(warnings.is_empty(), "{warnings:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn retarget_unwatch_failure_defers_and_retries() {
        let root = temp("retarget-unwatch-failure");
        fs::create_dir(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::write(&first, "first\n").unwrap();
        fs::write(&second, "second\n").unwrap();
        let first_canonical = first.canonicalize().unwrap();
        let second_canonical = second.canonicalize().unwrap();
        let link = root.join("link");
        symlink(&first, &link).unwrap();
        let targets = vec![target(&link, RecursiveMode::NonRecursive)];
        let mut watcher = FakeWatcher::default();
        let mut active = BTreeMap::new();
        let mut warnings = Vec::new();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);

        let next = root.join("link.new");
        symlink(&second, &next).unwrap();
        fs::rename(&next, &link).unwrap();
        watcher.unwatch_result = Some(Err(notify::Error::new(notify::ErrorKind::Generic(
            "injected unwatch failure".into(),
        ))));
        let before = watcher.operations.len();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(watcher.operations.len(), before + 1);
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Unwatch(first_canonical.clone()))
        );
        assert!(active.contains_key(&first_canonical));
        assert!(!active.contains_key(&second_canonical));
        assert_eq!(warnings.len(), 1);

        warnings.clear();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(
            &watcher.operations[watcher.operations.len() - 2..],
            [
                FakeOperation::Unwatch(first_canonical.clone()),
                FakeOperation::Watch(second_canonical.clone(), RecursiveMode::NonRecursive),
            ]
        );
        assert!(!active.contains_key(&first_canonical));
        assert!(active.contains_key(&second_canonical));
        let settled = watcher.operations.len();
        reconcile_watches(&mut watcher, targets, &mut active, &mut warnings);
        assert_eq!(watcher.operations.len(), settled);
        assert!(warnings.is_empty(), "{warnings:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn retarget_watch_failure_retries_only_the_missing_target() {
        let root = temp("retarget-watch-failure");
        fs::create_dir(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::write(&first, "first\n").unwrap();
        fs::write(&second, "second\n").unwrap();
        let first_canonical = first.canonicalize().unwrap();
        let second_canonical = second.canonicalize().unwrap();
        let link = root.join("link");
        symlink(&first, &link).unwrap();
        let targets = vec![target(&link, RecursiveMode::NonRecursive)];
        let mut watcher = FakeWatcher::default();
        let mut active = BTreeMap::new();
        let mut warnings = Vec::new();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);

        let next = root.join("link.new");
        symlink(&second, &next).unwrap();
        fs::rename(&next, &link).unwrap();
        watcher.watch_result = Some(Err(notify::Error::new(notify::ErrorKind::Generic(
            "injected watch failure".into(),
        ))));
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert!(active.is_empty());
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Watch(
                second_canonical.clone(),
                RecursiveMode::NonRecursive
            ))
        );
        assert!(
            !watcher
                .operations
                .contains(&FakeOperation::Unwatch(second_canonical.clone()))
        );

        warnings.clear();
        let before = watcher.operations.len();
        reconcile_watches(&mut watcher, targets.clone(), &mut active, &mut warnings);
        assert_eq!(watcher.operations.len(), before + 1);
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Watch(
                second_canonical.clone(),
                RecursiveMode::NonRecursive
            ))
        );
        assert!(active.contains_key(&second_canonical));
        assert!(!active.contains_key(&first_canonical));
        let settled = watcher.operations.len();
        reconcile_watches(&mut watcher, targets, &mut active, &mut warnings);
        assert_eq!(watcher.operations.len(), settled);
        assert!(warnings.is_empty(), "{warnings:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn canonical_aliases_share_one_watch() {
        let root = temp("canonical-aliases");
        fs::create_dir(&root).unwrap();
        let actual = root.join("actual");
        fs::create_dir(&actual).unwrap();
        let canonical = actual.canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        symlink(&actual, &first).unwrap();
        symlink(&actual, &second).unwrap();
        let mut watcher = FakeWatcher::default();
        let mut active = BTreeMap::new();
        let mut warnings = Vec::new();
        reconcile_watches(
            &mut watcher,
            vec![
                target(&first, RecursiveMode::NonRecursive),
                target(&second, RecursiveMode::Recursive),
            ],
            &mut active,
            &mut warnings,
        );
        assert_eq!(
            watcher.operations,
            [FakeOperation::Watch(
                canonical.clone(),
                RecursiveMode::Recursive
            )]
        );
        assert_eq!(active.len(), 1);

        let settled = watcher.operations.len();
        reconcile_watches(
            &mut watcher,
            vec![target(&second, RecursiveMode::Recursive)],
            &mut active,
            &mut warnings,
        );
        assert_eq!(watcher.operations.len(), settled);
        reconcile_watches(&mut watcher, vec![], &mut active, &mut warnings);
        assert_eq!(
            watcher.operations.last(),
            Some(&FakeOperation::Unwatch(canonical))
        );
        assert!(active.is_empty());
        assert!(warnings.is_empty(), "{warnings:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_unresolvable_target_preserves_active_watches() {
        let root = temp("unresolvable-target");
        fs::create_dir(&root).unwrap();
        let actual = root.join("actual");
        fs::write(&actual, "contents\n").unwrap();
        let canonical = actual.canonicalize().unwrap();
        let mut watcher = FakeWatcher::default();
        let mut active = BTreeMap::new();
        let mut warnings = Vec::new();
        reconcile_watches(
            &mut watcher,
            vec![target(&actual, RecursiveMode::NonRecursive)],
            &mut active,
            &mut warnings,
        );
        let settled = watcher.operations.len();
        let dangling = root.join("dangling");
        symlink(root.join("missing"), &dangling).unwrap();
        reconcile_watches(
            &mut watcher,
            vec![target(&dangling, RecursiveMode::NonRecursive)],
            &mut active,
            &mut warnings,
        );
        assert_eq!(watcher.operations.len(), settled);
        assert!(active.contains_key(&canonical));
        assert_eq!(warnings.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn watcher_reports_real_file_changes() {
        let root = temp("watch");
        fs::create_dir(&root).unwrap();
        let watch = Watch::new(vec![target(&root, RecursiveMode::NonRecursive)]);
        assert!(watch.warnings().is_empty(), "{:?}", watch.warnings());
        fs::write(root.join("event.json"), b"{}").unwrap();
        watch
            .receiver()
            .recv_timeout(Duration::from_secs(5))
            .expect("filesystem notification");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reconcile_rewatches_an_atomically_replaced_file() {
        use notify::event::ModifyKind;

        let root = temp("atomic-replace");
        fs::create_dir(&root).unwrap();
        let file = root.join("HEAD");
        fs::write(&file, "first\n").unwrap();
        let mut watch = Watch::new(vec![target(&file, RecursiveMode::NonRecursive)]);
        assert!(watch.warnings().is_empty(), "{:?}", watch.warnings());

        let replacement = root.join("HEAD.new");
        fs::write(&replacement, "second\n").unwrap();
        fs::rename(&replacement, &file).unwrap();
        let replaced =
            wait_for_recorded_event(&watch, "the old watch's replacement event", |recorded| {
                recorded.event.paths.iter().any(|path| path == &file)
                    && matches!(
                        &recorded.event.kind,
                        EventKind::Modify(ModifyKind::Name(_)) | EventKind::Remove(_)
                    )
            });
        watch.reconcile(vec![target(&file, RecursiveMode::NonRecursive)]);
        assert!(watch.warnings().is_empty(), "{:?}", watch.warnings());

        // The raw stream bypasses unit-notification coalescing. Since the old
        // contents were written before watching and the replacement at another
        // path, a newer data event for this exact path proves this write was seen.
        fs::write(&file, "third\n").unwrap();
        wait_for_recorded_event(&watch, "the post-replacement data event", |recorded| {
            recorded.sequence > replaced.sequence
                && recorded.event.paths.len() == 1
                && recorded.event.paths[0] == file
                && matches!(&recorded.event.kind, EventKind::Modify(ModifyKind::Data(_)))
        });
        drop(watch);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconcile_adds_new_directories_and_removes_stale_watches() {
        let root = temp("reconcile");
        let child = root.join("child");
        fs::create_dir_all(&child).unwrap();
        let mut watch = Watch::new(vec![]);
        watch.reconcile(vec![
            target(&root, RecursiveMode::NonRecursive),
            target(&child, RecursiveMode::NonRecursive),
        ]);
        assert_eq!(watch.active.len(), 2, "{:?}", watch.warnings());
        watch.reconcile(vec![target(&root, RecursiveMode::NonRecursive)]);
        assert!(watch.active.contains_key(&root));
        assert!(!watch.active.contains_key(&child));
        fs::remove_dir_all(root).unwrap();
    }
}
