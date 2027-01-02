//! Bounded child processes (LEON-PROC, values ratified 2026-12-28): every
//! external child leon starts gets a deadline and a per-stream output cap;
//! on timeout or over-cap the child's whole process group is killed, the
//! child reaped and the failure said — truncation is a visible gap, never
//! a shorter answer taken as the whole. Two mechanisms bound what a
//! misbehaving child tree can hold, because leon is long-lived and a
//! leak accumulates on every refresh: the group kill takes descendants
//! down with the child, and each drain polls its solely owned pipe only
//! until the same absolute deadline, so even a descendant that escaped the
//! group (a new session) cannot hold a drain thread or an fd past the bound
//! (review rounds 1 and 2). Leon is a display tool, not a gate: callers degrade the
//! display on the said error (a warning, a gap note, an absent row)
//! rather than failing closed, exactly as they already degrade on a
//! spawn failure.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Per-stream output cap for bounded children (1 MiB, ratified 2026-12-28).
pub(crate) const OUTPUT_CAP: usize = 1 << 20;

/// Deadline for external children (10 s, ratified 2026-12-28).
pub(crate) const CHILD_WAITS: Duration = Duration::from_secs(10);

/// What a capped drain hands back: the bytes read, or the say.
type Arriving = mpsc::Receiver<Result<Vec<u8>, String>>;

/// A drain remains owned until its thread has exited. Dropping this guard
/// cancels polling and joins the thread, so an early wait error cannot release
/// a caller's concurrency slot while pipe fds and buffers are still alive.
struct Drain {
    result: Arriving,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drain {
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Drain {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
static ACTIVE_DRAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
struct ActiveDrain;

#[cfg(test)]
impl ActiveDrain {
    fn new() -> Self {
        ACTIVE_DRAINS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

#[cfg(test)]
impl Drop for ActiveDrain {
    fn drop(&mut self) {
        ACTIVE_DRAINS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Wait until a pipe can be read without blocking, or until the absolute
/// deadline. Each pipe has exactly one reader, so readiness cannot be stolen
/// by a competing consumer before the read. This needs no post-spawn fcntl
/// setup: setup time cannot restart or extend a caller's deadline.
#[cfg(unix)]
fn wait_readable(
    fd: std::os::unix::io::RawFd,
    deadline: Instant,
    who: &str,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        let left = deadline.saturating_duration_since(now);
        let millis = left.as_millis().min(i32::MAX as u128) as i32;
        // Round up so a sub-millisecond remainder cannot become a busy loop.
        // Short slices let Drain::stop wake and join a drain on an early return.
        let timeout = (if left.as_nanos() > millis as u128 * 1_000_000 && millis < i32::MAX {
            millis + 1
        } else {
            millis
        })
        .min(10);
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout) };
        if cancel.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if ready > 0 {
            if descriptor.revents & libc::POLLNVAL != 0 {
                return Err(format!(
                    "{who}: polling its output gave an invalid descriptor"
                ));
            }
            return Ok(Instant::now() < deadline);
        }
        if ready == 0 {
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(format!("{who}: polling its output: {error}"));
    }
}

/// Drain `from` on a thread of its own, reading at most `cap` bytes and
/// giving up at `deadline`. Past the cap the flag is set so the wait loop
/// can kill the child promptly instead of waiting out the deadline
/// against a full pipe, and the result is the over-cap say. On Unix,
/// `poll` bounds the wait before every read; one reader owns each pipe, so
/// the subsequent read cannot block waiting for readiness to arrive.
#[cfg(unix)]
fn drain_capped(
    mut from: impl Read + AsRawFd + Send + 'static,
    cap: usize,
    over: Arc<AtomicBool>,
    who: String,
    deadline: Instant,
) -> Drain {
    let (done, result) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_reader = cancel.clone();
    let handle = std::thread::spawn(move || {
        #[cfg(test)]
        let _active = ActiveDrain::new();
        let mut bytes = Vec::new();
        let mut piece = [0u8; 64 * 1024];
        let result = loop {
            match wait_readable(from.as_raw_fd(), deadline, &who, &cancel_reader) {
                Ok(true) => {}
                Ok(false) => {
                    break Err(format!(
                        "{who}'s output did not finish within the bound; said as a gap"
                    ));
                }
                Err(error) => break Err(error),
            }
            // Read only the remaining allowance (cap + 1 - held), and
            // reserve exactly that much: Vec's geometric growth would
            // otherwise double the allocation to 2x cap when the overflow
            // byte is appended, so the claimed memory bound would not
            // hold (review rounds 3 and 4, look).
            let want = (cap + 1 - bytes.len()).min(piece.len());
            bytes.reserve_exact(want);
            match from.read(&mut piece[..want]) {
                Ok(0) => break Ok(bytes),
                Ok(n) => {
                    bytes.extend_from_slice(&piece[..n]);
                    if bytes.len() > cap {
                        over.store(true, Ordering::SeqCst);
                        break Err(format!(
                            "{who} wrote more than {cap} bytes on a stream; stopped and said"
                        ));
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => break Err(format!("{who}: reading its output: {error}")),
            }
        };
        // The receiver is gone when the wait was given up: nothing to tell.
        let _ = done.send(result);
    });
    Drain {
        result,
        cancel,
        handle: Some(handle),
    }
}

#[cfg(not(unix))]
compile_error!("leon child processes require Unix pollable pipes");

/// Collect a drain's result within the remaining deadline. Even an
/// already-queued result is late when the deadline has passed.
fn collect(result: &Arriving, deadline: Instant, who: &str) -> Result<Vec<u8>, String> {
    let expired = || {
        format!("{who} ended, but something it started still holds its output at the time limit")
    };
    if Instant::now() >= deadline {
        return Err(expired());
    }
    let left = deadline.saturating_duration_since(Instant::now());
    match result.recv_timeout(left) {
        Ok(done) if Instant::now() < deadline => done,
        Ok(_) | Err(_) => Err(expired()),
    }
}

/// Stop `child` and its whole process group, then reap it. The group
/// kill takes descendants down with the child so the pipes reach EOF and
/// the readers finish (review round 1, blocking). A descendant that
/// moved itself to another process group escapes the kill and survives
/// as a process; the polled drains still bound our own threads and fds at
/// the deadline (review round 2, look).
#[cfg(unix)]
fn stop(child: &mut Child) {
    unsafe extern "C" {
        fn killpg(pgrp: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    // The child leads its own group (process_group(0) at spawn), so its
    // pid is the group id. A group already gone is not an error here.
    let _ = unsafe { killpg(child.id() as i32, SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

/// Stop `child` and reap it (non-unix fallback: no process groups).
#[cfg(not(unix))]
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Wait for `child` within `waits`, reading at most `cap` bytes on each of
/// stdout and stderr. On timeout or over-cap the child's group is killed,
/// the child reaped and the failure returned saying so.
pub(crate) fn wait_bounded(
    child: Child,
    who: &str,
    waits: Duration,
    cap: usize,
) -> Result<Output, String> {
    wait_until(child, who, Instant::now() + waits, cap, waits)
}

/// Wait against an absolute deadline. In particular, do not derive a fresh
/// deadline after spawning or preparing the drains: related callers supply
/// one clock for the whole operation.
fn wait_until(
    mut child: Child,
    who: &str,
    deadline: Instant,
    cap: usize,
    waits: Duration,
) -> Result<Output, String> {
    if Instant::now() >= deadline {
        stop(&mut child);
        return Err(format!("{who} did not answer within {} s", waits.as_secs()));
    }
    let Some(stdout) = child.stdout.take() else {
        stop(&mut child);
        return Err(format!("{who}'s stdout is piped"));
    };
    let Some(stderr) = child.stderr.take() else {
        stop(&mut child);
        return Err(format!("{who}'s stderr is piped"));
    };
    let over = Arc::new(AtomicBool::new(false));
    let reader = drain_capped(stdout, cap, over.clone(), who.to_string(), deadline);
    let said = drain_capped(stderr, cap, over.clone(), who.to_string(), deadline);
    // Poll with a short backoff: a flat 50 ms sleep would add up to 50 ms
    // to every short-lived probe, and leon runs many sequentially on each
    // refresh (review round 1, look).
    let mut nap = Duration::from_millis(1);
    let status = loop {
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(format!("{who} did not answer within {} s", waits.as_secs()));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                stop(&mut child);
                return Err(format!("could not wait for {who}: {error}"));
            }
        }
        if over.load(Ordering::SeqCst) {
            stop(&mut child);
            return Err(format!(
                "{who} wrote more than {cap} bytes on a stream; stopped and said"
            ));
        }
        std::thread::sleep(nap.min(deadline.saturating_duration_since(Instant::now())));
        nap = (nap * 2).min(Duration::from_millis(8));
    };
    // The same absolute deadline covers reading what it printed: a process
    // it started may hold the pipes open after it ended. When that happens
    // the group is stopped so the readers see EOF and finish.
    let stdout = match collect(&reader.result, deadline, who) {
        Ok(bytes) => bytes,
        Err(error) => {
            stop(&mut child);
            return Err(error);
        }
    };
    let stderr = match collect(&said.result, deadline, who) {
        Ok(bytes) => bytes,
        Err(error) => {
            stop(&mut child);
            return Err(error);
        }
    };
    if Instant::now() >= deadline {
        stop(&mut child);
        return Err(format!("{who} did not answer within {} s", waits.as_secs()));
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Spawn `command` with no stdin, in a process group of its own so the
/// group can be killed whole on give-up.
fn spawn_bounded(command: &mut Command, who: &str) -> Result<Child, String> {
    #[cfg(unix)]
    command.process_group(0);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start {who}: {error}"))
}

/// Spawn and wait with the ratified per-child values. This ordinary limit
/// starts after spawn; shared-deadline callers use `output_bounded_until` to
/// include spawn in one absolute clock.
pub(crate) fn output_bounded(command: &mut Command, who: &str) -> Result<Output, String> {
    let child = spawn_bounded(command, who)?;
    wait_bounded(child, who, CHILD_WAITS, OUTPUT_CAP)
}

/// Spawn, then wait against an absolute deadline shared by related reads.
/// The deadline is checked before and immediately after spawn; a synchronous
/// OS spawn itself cannot be preempted from userspace. The caller separately
/// applies the ordinary per-child limit. The offline reporter shares this
/// module but has no PR-status caller.
#[allow(dead_code)]
pub(crate) fn output_bounded_until(
    command: &mut Command,
    who: &str,
    deadline: Instant,
) -> Result<Output, String> {
    if Instant::now() >= deadline {
        return Err(format!("{who} exceeded its deadline before starting"));
    }
    let waits = deadline.saturating_duration_since(Instant::now());
    let mut child = spawn_bounded(command, who)?;
    if Instant::now() >= deadline {
        stop(&mut child);
        return Err(format!("{who} exceeded its deadline while starting"));
    }
    wait_until(child, who, deadline, OUTPUT_CAP, waits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawned(args: &[&str]) -> Child {
        let mut command = Command::new("sh");
        command.args(args);
        #[cfg(unix)]
        command.process_group(0);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// The state `ps` reports for `pid`, trimmed.
    fn stat_of(pid: u32) -> String {
        let out = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The direct child is reaped by `stop`'s wait: `ps` lists nothing
    /// for it. A zombie would mean killed but not reaped — the gap this
    /// assertion exists to catch (review round 1, look).
    fn assert_reaped(pid: u32) {
        let stat = stat_of(pid);
        assert!(stat.is_empty(), "pid {pid} not reaped: {stat:?}");
    }

    /// An orphaned descendant is reaped by its new parent, not by us, so
    /// it may briefly show as a zombie: gone or `Z` both mean dead.
    fn assert_dead(pid: u32) {
        let stat = stat_of(pid);
        assert!(
            stat.is_empty() || stat.starts_with('Z'),
            "pid {pid} still alive: {stat:?}"
        );
    }

    #[test]
    fn an_expired_absolute_deadline_never_spawns_a_child() {
        let marker = std::env::temp_dir().join(format!(
            "leon-child-expired-deadline-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let mut command = Command::new("sh");
        command.args(["-c", &format!("printf started > {}", marker.display())]);

        let error =
            output_bounded_until(&mut command, "sh", Instant::now() - Duration::from_secs(1))
                .unwrap_err();

        assert!(error.contains("before starting"), "{error}");
        assert!(!marker.exists(), "an expired deadline spawned a child");
    }

    #[test]
    fn an_expired_collection_rejects_already_queued_output() {
        let (sender, receiver) = mpsc::channel();
        sender.send(Ok(vec![b'x'])).unwrap();
        let error = collect(&receiver, Instant::now() - Duration::from_secs(1), "sh").unwrap_err();
        assert!(error.contains("time limit"), "{error}");
    }

    /// LEON-PROC: a child that hangs is killed, reaped and said at the
    /// bound — and the kill and reap actually happened (review round 1,
    /// look): the process is dead afterwards, not merely reported on.
    /// The bound replaced by none, the wait runs out the child.
    #[test]
    fn a_child_that_hangs_is_killed_reaped_and_said() {
        let child = spawned(&["-c", "exec sleep 5"]);
        let pid = child.id();
        let started = Instant::now();
        let error = wait_bounded(child, "sh", Duration::from_secs(1), OUTPUT_CAP).unwrap_err();
        assert!(error.contains("did not answer within 1 s"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the bound held, in {:?}",
            started.elapsed()
        );
        assert_reaped(pid);
    }

    /// LEON-PROC: a child that floods a stream is stopped at the cap and
    /// said, never read whole — and stopped for real. The cap removed,
    /// the whole flood is read.
    #[test]
    fn a_child_that_floods_is_stopped_at_the_cap_and_said() {
        let cap = 4096;
        let child = spawned(&["-c", "head -c 1000000 /dev/zero"]);
        let pid = child.id();
        let error = wait_bounded(child, "sh", Duration::from_secs(10), cap).unwrap_err();
        assert!(error.contains("wrote more than 4096 bytes"), "{error}");
        assert!(error.contains("stopped and said"), "{error}");
        assert_reaped(pid);
    }

    /// LEON-PROC review round 1 (blocking): a descendant holding the
    /// pipes open does not outlive the bound. `sh` starts a `sleep` that
    /// inherits stdout and stderr, then waits for it; killing only the
    /// direct child would leave the sleep holding the pipes and the
    /// drain threads blocked — a thread and two fds leaked per refresh
    /// in a long-lived display. The group kill takes the sleep too, the
    /// pipes reach EOF and the readers finish. The group kill removed,
    /// the descendant survives and this test fails.
    #[test]
    fn a_descendant_holding_the_pipes_is_killed_with_the_group() {
        let pidfile = std::env::temp_dir().join(format!("leon-child-tree-{}", std::process::id()));
        let script = format!("sleep 60 & echo $! > {}; wait", pidfile.display());
        let child = spawned(&["-c", &script]);
        let direct = child.id();
        let started = Instant::now();
        let error = wait_bounded(child, "sh", Duration::from_secs(1), OUTPUT_CAP).unwrap_err();
        assert!(error.contains("did not answer within 1 s"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the bound held, in {:?}",
            started.elapsed()
        );
        let descendant: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pidfile);
        assert_reaped(direct);
        assert_dead(descendant);
    }

    /// LEON-PROC review round 2 (look): the same descendant, but the
    /// shell exits at once — the wait loop sees the exit immediately and
    /// it is the post-exit drain deadline that fires, so this vector
    /// exercises the post-exit `stop` calls the other vector cannot
    /// (there the shell is still alive at the bound). Removing those
    /// calls leaves the sleep alive and this test fails.
    #[test]
    fn a_descendant_holding_the_pipes_after_the_child_exited_is_stopped() {
        let pidfile =
            std::env::temp_dir().join(format!("leon-child-tree-exited-{}", std::process::id()));
        let script = format!("sleep 60 & echo $! > {}; exec true", pidfile.display());
        let child = spawned(&["-c", &script]);
        let direct = child.id();
        let started = Instant::now();
        let error = wait_bounded(child, "sh", Duration::from_secs(1), OUTPUT_CAP).unwrap_err();
        assert!(
            error.contains("bound") || error.contains("holds its output"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the bound held, in {:?}",
            started.elapsed()
        );
        let descendant: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pidfile);
        assert_reaped(direct);
        assert_dead(descendant);
    }

    /// LEON-PROC review round 2 (look): the drain gives up at its own
    /// deadline while a writer still holds the pipe open — the escaped-
    /// descendant case the group kill cannot reach. A read without a
    /// bounded readiness wait would hang here forever.
    #[cfg(unix)]
    #[test]
    fn a_drain_gives_up_at_its_deadline_while_a_writer_holds_the_pipe() {
        let mut command = Command::new("sh");
        command.process_group(0);
        let mut child = command
            .args(["-c", "exec sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let over = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + Duration::from_secs(1);
        let arriving = drain_capped(stdout, OUTPUT_CAP, over, "sh".to_string(), deadline);
        let started = Instant::now();
        let result = arriving
            .result
            .recv_timeout(Duration::from_secs(3))
            .expect("the drain answers at its deadline");
        let error = result.unwrap_err();
        assert!(error.contains("did not finish within the bound"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the drain bound held, in {:?}",
            started.elapsed()
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn escaped_writer_helper() {
        let Some(pidfile) = std::env::var_os("LEON_CHILD_WRITER_PIDFILE") else {
            return;
        };
        let result = unsafe { libc::setsid() };
        assert!(
            result >= 0,
            "setsid failed: {}",
            std::io::Error::last_os_error()
        );
        std::fs::write(pidfile, std::process::id().to_string()).unwrap();
        // Keep the inherited stdout/stderr pipes open without writing data.
        std::thread::sleep(Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn an_over_cap_return_joins_drains_with_an_escaped_writer() {
        const NAME: &str = "child::tests::an_over_cap_return_joins_drains_with_an_escaped_writer";
        if std::env::var_os("LEON_CHILD_TEST_DRAIN_JOIN").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env("LEON_CHILD_TEST_DRAIN_JOIN", "1")
                .args(["--exact", NAME, "--test-threads=1"])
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

        let pidfile = std::env::temp_dir().join(format!(
            "leon-child-drain-join-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        let script = r#""$LEON_TEST_EXE" --exact child::tests::escaped_writer_helper --test-threads=1 &
while [ ! -s "$LEON_CHILD_WRITER_PIDFILE" ]; do sleep 0.05; done
head -c 2000000 /dev/zero"#;
        let mut command = Command::new("sh");
        command
            .args(["-c", script])
            .env("LEON_TEST_EXE", std::env::current_exe().unwrap())
            .env("LEON_CHILD_WRITER_PIDFILE", &pidfile);
        command.process_group(0);
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let direct = child.id();
        let started = Instant::now();
        let error = wait_bounded(child, "sh", Duration::from_secs(10), 4096).unwrap_err();
        assert!(error.contains("wrote more than 4096 bytes"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "drain cleanup waited for the deadline in {:?}",
            started.elapsed()
        );
        assert_eq!(ACTIVE_DRAINS.load(Ordering::SeqCst), 0);
        assert_reaped(direct);

        let descendant: u32 = std::fs::read_to_string(&pidfile)
            .expect("the escaped writer was not ready before the flood")
            .trim()
            .parse()
            .unwrap();
        unsafe {
            libc::kill(descendant as i32, libc::SIGKILL);
        }
        assert_dead(descendant);
        let _ = std::fs::remove_file(pidfile);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_poll_is_said() {
        let error = wait_readable(
            i32::MAX,
            Instant::now() + Duration::from_secs(1),
            "sh",
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("invalid descriptor"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn an_absolute_deadline_kills_a_child_before_its_delayed_marker() {
        let marker = std::env::temp_dir().join(format!(
            "leon-child-absolute-deadline-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("sleep 0.2; printf late > {}; sleep 5", marker.display()),
        ]);
        let started = Instant::now();
        let error = output_bounded_until(&mut command, "sh", started + Duration::from_millis(100))
            .unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the absolute deadline did not stop the child in {:?}",
            started.elapsed()
        );
        assert!(!marker.exists(), "the child ran after its deadline");
        let _ = std::fs::remove_file(marker);
    }
}
