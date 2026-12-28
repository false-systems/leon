//! Bounded child processes (LEON-PROC, values ratified 2026-12-28): every
//! external child leon starts gets a deadline and a per-stream output cap;
//! on timeout or over-cap the child's whole process group is killed, the
//! child reaped and the failure said — truncation is a visible gap, never
//! a shorter answer taken as the whole. The group kill matters because
//! leon is long-lived: a descendant holding a pipe open would otherwise
//! leave a drain thread and two fds blocked past the deadline, leaked on
//! every refresh (review round 1, blocking). Leon is a display tool, not
//! a gate: callers degrade the display on the said error (a warning, a
//! gap note, an absent row) rather than failing closed, exactly as they
//! already degrade on a spawn failure.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Per-stream output cap for bounded children (1 MiB, ratified 2026-12-28).
pub(crate) const OUTPUT_CAP: usize = 1 << 20;

/// Deadline for external children (10 s, ratified 2026-12-28).
pub(crate) const CHILD_WAITS: Duration = Duration::from_secs(10);

/// What a capped drain hands back: the bytes read, or the over-cap say.
type Arriving = mpsc::Receiver<Result<Vec<u8>, String>>;

/// Drain `from` on a thread of its own, reading at most `cap + 1` bytes.
/// Past the cap the flag is set so the wait loop can kill the child
/// promptly instead of waiting out the deadline against a full pipe, and
/// the result is the over-cap say.
fn drain_capped(
    mut from: impl Read + Send + 'static,
    cap: usize,
    over: Arc<AtomicBool>,
    who: String,
) -> Arriving {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = from
            .by_ref()
            .take(cap as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("{who}: reading its output: {error}"));
        let result = match read {
            Ok(_) if bytes.len() > cap => {
                over.store(true, Ordering::SeqCst);
                Err(format!(
                    "{who} wrote more than {cap} bytes on a stream; stopped and said"
                ))
            }
            Ok(_) => Ok(bytes),
            Err(error) => Err(error),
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
/// kill is what bounds the drain threads' lifetime: a descendant holding
/// a pipe open dies with the group, the pipe reaches EOF and the readers
/// finish instead of leaking a thread and two fds per give-up (LEON-PROC
/// review round 1, blocking). A descendant that moved itself to another
/// process group escapes the group kill; that residual is documented.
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
    let over = Arc::new(AtomicBool::new(false));
    let reader = drain_capped(stdout, cap, over.clone(), who.to_string());
    let said = drain_capped(stderr, cap, over.clone(), who.to_string());
    let started = Instant::now();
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
    let deadline = started + waits;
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
/// group can be killed whole on give-up, and wait bounded with the
/// ratified values.
pub(crate) fn output_bounded(command: &mut Command, who: &str) -> Result<Output, String> {
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start {who}: {error}"))?;
    wait_bounded(child, who, CHILD_WAITS, OUTPUT_CAP)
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
}
