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

fn directory(targets: &mut Vec<WatchTarget>, path: PathBuf, recursive: RecursiveMode) {
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
        targets.push(WatchTarget { path, recursive });
    }
}

fn file(targets: &mut Vec<WatchTarget>, path: PathBuf) {
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        targets.push(WatchTarget {
            path,
            recursive: RecursiveMode::NonRecursive,
        });
    }
}

fn desired(targets: Vec<WatchTarget>) -> BTreeMap<PathBuf, RecursiveMode> {
    let mut desired = BTreeMap::new();
    for WatchTarget { path, recursive } in targets {
        desired
            .entry(path)
            .and_modify(|current| {
                if recursive == RecursiveMode::Recursive {
                    *current = recursive;
                }
            })
            .or_insert(recursive);
    }
    desired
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

pub struct Watch {
    watcher: Option<RecommendedWatcher>,
    active: BTreeMap<PathBuf, RecursiveMode>,
    receiver: Receiver<()>,
    pending: Arc<AtomicBool>,
    warnings: Vec<String>,
}

impl Watch {
    pub fn new(targets: Vec<WatchTarget>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let pending = Arc::new(AtomicBool::new(false));
        let callback_pending = pending.clone();
        let mut warnings = Vec::new();
        let watcher =
            match notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                match result {
                    Ok(event) if should_notify(&event) => {
                        send_notification(&callback_pending, &sender);
                    }
                    Ok(_) => {}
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
        let desired = desired(targets);
        let watcher = self.watcher.as_mut().unwrap();
        let removed: Vec<_> = self
            .active
            .keys()
            .filter(|path| !desired.contains_key(*path))
            .cloned()
            .collect();
        for path in removed {
            match watcher.unwatch(&path) {
                Ok(()) => {
                    self.active.remove(&path);
                }
                Err(error) => self
                    .warnings
                    .push(format!("Cannot unwatch {}: {error}", path.display())),
            }
        }
        for (path, recursive) in &desired {
            if self.active.get(path) == Some(recursive) {
                continue;
            }
            match watcher.watch(path, *recursive) {
                Ok(()) => {
                    self.active.insert(path.clone(), *recursive);
                }
                Err(error) => self
                    .warnings
                    .push(format!("Cannot watch {}: {error}", path.display())),
            }
        }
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
        directory(&mut targets, checkout.clone(), RecursiveMode::NonRecursive);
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
        directory(&mut targets, common.clone(), RecursiveMode::NonRecursive);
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
        directory(&mut targets, common.clone(), RecursiveMode::NonRecursive);
        directory(
            &mut targets,
            common.join("false"),
            RecursiveMode::NonRecursive,
        );
        directory(
            &mut targets,
            common.join("false/occurrences"),
            RecursiveMode::NonRecursive,
        );
        directory(&mut targets, common.join("refs"), RecursiveMode::Recursive);
        file(&mut targets, common.join("HEAD"));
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

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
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
        let watch = Watch {
            watcher: None,
            active: BTreeMap::new(),
            receiver,
            pending,
            warnings: vec![],
        };

        assert!(watch.take());
        assert!(!watch.take());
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
