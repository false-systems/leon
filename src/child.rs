//! Bounded child processes (LEON-PROC, values ratified 2026-12-28): every
//! external child leon starts gets a deadline and a per-stream output cap;
//! on timeout or over-cap the child is killed, reaped and the failure is
//! said — truncation is a visible gap, never a shorter answer taken as the
//! whole. Leon is a display tool, not a gate: callers degrade the display
//! on the said error (a warning, a gap note, an absent row) rather than
//! failing closed, exactly as they already degrade on a spawn failure.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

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

/// Wait for `child` within `waits`, reading at most `cap` bytes on each of
/// stdout and stderr. On timeout or over-cap the child is killed and
/// reaped and the failure is returned saying so.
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
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return Err(format!("could not wait for {who}: {error}")),
        }
        if over.load(Ordering::SeqCst) {
            // Killed and reaped; a kill that fails leaves a process that
            // already ended. The drains are given up on below.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{who} wrote more than {cap} bytes on a stream; stopped and said"
            ));
        }
        if started.elapsed() > waits {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{who} did not answer within {} s", waits.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // The same deadline covers reading what it printed: a process it
    // started may hold the pipes open after it ended.
    let deadline = started + waits;
    let stdout = collect(&reader, deadline, who)?;
    let stderr = collect(&said, deadline, who)?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Spawn `command` with no stdin and wait bounded with the ratified values.
pub(crate) fn output_bounded(command: &mut Command, who: &str) -> Result<Output, String> {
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
        Command::new("sh")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// LEON-PROC: a child that hangs is killed, reaped and said at the
    /// bound. The bound replaced by none, the wait runs out the child.
    #[test]
    fn a_child_that_hangs_is_killed_reaped_and_said() {
        let started = Instant::now();
        let error = wait_bounded(
            spawned(&["-c", "exec sleep 5"]),
            "sh",
            Duration::from_secs(1),
            OUTPUT_CAP,
        )
        .unwrap_err();
        assert!(error.contains("did not answer within 1 s"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the bound held, in {:?}",
            started.elapsed()
        );
    }

    /// LEON-PROC: a child that floods a stream is stopped at the cap and
    /// said, never read whole. The cap removed, the whole flood is read.
    #[test]
    fn a_child_that_floods_is_stopped_at_the_cap_and_said() {
        let cap = 4096;
        let error = wait_bounded(
            spawned(&["-c", "head -c 1000000 /dev/zero"]),
            "sh",
            Duration::from_secs(10),
            cap,
        )
        .unwrap_err();
        assert!(error.contains("wrote more than 4096 bytes"), "{error}");
        assert!(error.contains("stopped and said"), "{error}");
    }
}
