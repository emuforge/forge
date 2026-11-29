//! Running sessions side by side, each in its own process with a time limit.

use std::io;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How a session's process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// By itself, with success.
    Done,
    /// By itself, with a failure status or a signal.
    Crashed,
    /// Killed at its time limit.
    TimedOut,
}

/// Kills the process if it is still there when dropped.
struct Reaper(Child);

impl Drop for Reaper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs `command` to its end or for `limit`, whichever comes first. No
/// process is left behind.
///
/// # Errors
/// The process could not be started or waited for.
pub fn supervise(command: &mut Command, limit: Duration) -> io::Result<Ended> {
    let mut child = Reaper(command.spawn()?);
    let end = Instant::now() + limit;
    loop {
        if let Some(status) = child.0.try_wait()? {
            return Ok(if status.success() { Ended::Done } else { Ended::Crashed });
        }
        if Instant::now() >= end {
            return Ok(Ended::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Calls `work` on every item, `workers` at a time.
pub fn each<T: Send>(items: Vec<T>, workers: usize, work: impl Fn(T) + Sync) {
    let items = Mutex::new(items.into_iter());
    let next = || items.lock().unwrap_or_else(std::sync::PoisonError::into_inner).next();
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1) {
            scope.spawn(|| {
                while let Some(item) = next() {
                    work(item);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn every_item_is_worked_on_once() {
        let sum = AtomicU64::new(0);
        each((1..=100).collect(), 7, |n: u64| {
            sum.fetch_add(n, Ordering::Relaxed);
        });
        assert_eq!(sum.into_inner(), 5050);
    }

    #[cfg(unix)]
    #[test]
    fn a_process_past_its_limit_is_killed_and_a_failure_is_told_from_success() {
        let run = |program: &str, args: &[&str], ms| {
            supervise(Command::new(program).args(args), Duration::from_millis(ms)).unwrap()
        };
        let start = Instant::now();
        assert_eq!(run("sleep", &["30"], 100), Ended::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(run("true", &[], 5000), Ended::Done);
        assert_eq!(run("false", &[], 5000), Ended::Crashed);
    }
}
