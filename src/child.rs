//! Bounded child processes (LEON-PROC, values ratified 2026-12-28): every
//! external child leon starts gets a deadline and a per-stream output cap;
//! on timeout or over-cap the child's whole process group is killed, the
//! child reaped and the failure said — truncation is a visible gap, never
//! a shorter answer taken as the whole. Two mechanisms bound what a
//! misbehaving child tree can hold, because leon is long-lived and a
//! leak accumulates on every refresh: the group kill takes descendants
//! down with the child, and the drains read non-blocking with their own
//! deadline, so even a descendant that escaped the group (a new session)
//! cannot hold a drain thread or an fd past the bound (review rounds 1
//! and 2). Leon is a display tool, not a gate: callers degrade the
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

/// Put a pipe read end into non-blocking mode so its drain can give up
/// at the deadline even while something still holds the write end
/// (review round 2, look): a blocked read cannot be interrupted from
/// outside, but a non-blocking one returns WouldBlock and the drain
/// loop can stop itself. No libc crate — two foreign calls, the
/// journal.rs pattern. A failed setup is said, never ignored: a
/// blocking drain would hold its thread and fd past the deadline
/// exactly when a descendant escapes the group kill (review round 3,
/// look).
#[cfg(unix)]
fn set_nonblocking(fd: std::os::unix::io::RawFd, who: &str) -> Result<(), String> {
    #[cfg(test)]
    if std::env::var_os("LEON_CHILD_TEST_FAIL_SETUP").is_some() {
        // Test hook for the re-exec vector below: the re-exec pattern
        // keeps the injection away from parallel tests (review round 5,
        // look).
        return Err(format!("{who}: injected setup failure (test hook)"));
    }
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    #[cfg(target_os = "macos")]
    const O_NONBLOCK: i32 = 0x4;
    #[cfg(not(target_os = "macos"))]
    const O_NONBLOCK: i32 = 0x800;
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags < 0 {
        return Err(format!(
            "{who}: cannot read the pipe's flags (fcntl F_GETFL failed), so the drain's deadline would not hold; said"
        ));
    }
    if unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
        return Err(format!(
            "{who}: cannot make the pipe non-blocking (fcntl F_SETFL failed), so the drain's deadline would not hold; said"
        ));
    }
    Ok(())
}

/// Drain `from` on a thread of its own, reading at most `cap` bytes and
/// giving up at `deadline`. Past the cap the flag is set so the wait loop
/// can kill the child promptly instead of waiting out the deadline
/// against a full pipe, and the result is the over-cap say. On unix the
/// read end is non-blocking (set by the caller), so a writer that keeps
/// the pipe open past the deadline — a descendant that escaped the group
/// kill — cannot hold this thread or its fd past the bound either: the
/// loop sees WouldBlock, checks the deadline and stops itself (review
/// round 2, look).
fn drain_capped(
    mut from: impl Read + Send + 'static,
    cap: usize,
    over: Arc<AtomicBool>,
    who: String,
    deadline: Instant,
) -> Arriving {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut piece = [0u8; 64 * 1024];
        let result = loop {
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
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break Err(format!(
                            "{who}'s output did not finish within the bound; said as a gap"
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => break Err(format!("{who}: reading its output: {error}")),
            }
        };
        // The receiver is gone when the wait was given up: nothing to tell.
        let _ = done.send(result);
    });
    result
}

/// Collect a drain's result within the remaining deadline.
fn collect(result: &Arriving, deadline: Instant, who: &str) -> Result<Vec<u8>, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    match result.recv_timeout(left) {
        Ok(done) => done,
        Err(_) => Err(format!(
            "{who} ended, but something it started still holds its output at the time limit"
        )),
    }
}

/// Stop `child` and its whole process group, then reap it. The group
/// kill takes descendants down with the child so the pipes reach EOF and
/// the readers finish (review round 1, blocking). A descendant that
/// moved itself to another process group escapes the kill and survives
/// as a process; the non-blocking drains still bound our own threads and
/// fds at the deadline (review round 2, look).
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
    mut child: Child,
    who: &str,
    waits: Duration,
    cap: usize,
) -> Result<Output, String> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{who}'s stdout is piped"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("{who}'s stderr is piped"))?;
    // The child is already spawned at this point: a failed setup must
    // not return through `?` and leave it running without a deadline and
    // unreaped — stop it first (review round 4, blocking).
    #[cfg(unix)]
    {
        if let Err(error) = set_nonblocking(stdout.as_raw_fd(), who)
            .and_then(|()| set_nonblocking(stderr.as_raw_fd(), who))
        {
            stop(&mut child);
            return Err(error);
        }
    }
    let over = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let deadline = started + waits;
    let reader = drain_capped(stdout, cap, over.clone(), who.to_string(), deadline);
    let said = drain_capped(stderr, cap, over.clone(), who.to_string(), deadline);
    // Poll with a short backoff: a flat 50 ms sleep would add up to 50 ms
    // to every short-lived probe, and leon runs many sequentially on each
    // refresh (review round 1, look).
    let mut nap = Duration::from_millis(1);
    let status = loop {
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
        if started.elapsed() > waits {
            stop(&mut child);
            return Err(format!("{who} did not answer within {} s", waits.as_secs()));
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(8));
    };
    // The same deadline covers reading what it printed: a process it
    // started may hold the pipes open after it ended. When that happens
    // the group is stopped so the readers see EOF and finish.
    let stdout = match collect(&reader, deadline, who) {
        Ok(bytes) => bytes,
        Err(error) => {
            stop(&mut child);
            return Err(error);
        }
    };
    let stderr = match collect(&said, deadline, who) {
        Ok(bytes) => bytes,
        Err(error) => {
            stop(&mut child);
            return Err(error);
        }
    };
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

/// Spawn and wait with the ratified per-child values.
pub(crate) fn output_bounded(command: &mut Command, who: &str) -> Result<Output, String> {
    let child = spawn_bounded(command, who)?;
    wait_bounded(child, who, CHILD_WAITS, OUTPUT_CAP)
}

/// Spawn and wait no later than an absolute deadline shared by related reads.
/// The caller separately applies the ordinary per-child limit. The offline
/// reporter shares this module but has no PR-status caller.
#[allow(dead_code)]
pub(crate) fn output_bounded_until(
    command: &mut Command,
    who: &str,
    deadline: Instant,
) -> Result<Output, String> {
    if Instant::now() >= deadline {
        return Err(format!("{who} exceeded its deadline before starting"));
    }
    let mut child = spawn_bounded(command, who)?;
    let waits = deadline.saturating_duration_since(Instant::now());
    if waits.is_zero() {
        stop(&mut child);
        return Err(format!("{who} exceeded its deadline while starting"));
    }
    wait_bounded(child, who, waits, OUTPUT_CAP)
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
    /// descendant case the group kill cannot reach. A blocking read
    /// would hang here forever; the deadline check removed, the drain
    /// loops on WouldBlock forever and this test fails.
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
        set_nonblocking(stdout.as_raw_fd(), "sh").unwrap();
        let over = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + Duration::from_secs(1);
        let arriving = drain_capped(stdout, OUTPUT_CAP, over, "sh".to_string(), deadline);
        let started = Instant::now();
        let result = arriving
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

    /// LEON-PROC review round 4 (blocking): a failed non-blocking setup
    /// is said. Vectored with a bad descriptor.
    #[cfg(unix)]
    #[test]
    fn a_failed_nonblocking_setup_is_said() {
        let error = set_nonblocking(-1, "sh").unwrap_err();
        assert!(error.contains("fcntl"), "{error}");
        assert!(error.contains("said"), "{error}");
    }

    /// LEON-PROC review rounds 4 and 5 (blocking, look): the composition
    /// — a setup failure inside wait_bounded stops and reaps the
    /// already-spawned child instead of returning through `?` and
    /// leaving it running without a deadline. Closing a live pipe's fd
    /// behind std's back cannot vector this (Rust's IO-safety runtime
    /// aborts on an owned descriptor closed twice), so the failure is
    /// injected through a test-only env hook and the test re-execs
    /// itself with only this test running, the pattern
    /// ui::live::git's env-isolated test uses, so the hook cannot
    /// disturb parallel tests. The stop call removed, the sleep
    /// survives and assert_reaped fails.
    #[cfg(unix)]
    #[test]
    fn a_failed_setup_stops_and_reaps_the_spawned_child() {
        const NAME: &str = "child::tests::a_failed_setup_stops_and_reaps_the_spawned_child";
        if std::env::var_os("LEON_CHILD_TEST_FAIL_SETUP").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env("LEON_CHILD_TEST_FAIL_SETUP", "1")
                .args(["--exact", NAME])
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
        let child = spawned(&["-c", "exec sleep 5"]);
        let pid = child.id();
        let error = wait_bounded(child, "sh", Duration::from_secs(10), OUTPUT_CAP).unwrap_err();
        assert!(error.contains("injected setup failure"), "{error}");
        assert_reaped(pid);
    }
}
