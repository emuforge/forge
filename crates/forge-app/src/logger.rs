//! The `log` backend: one line per record on stderr, or in a file where nobody sees stderr
//! (Android), with the time since the program started, the level and the target.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Writes records to stderr. The time is seconds since [`init`], which is
/// what a session log is read by; it needs no clock or time zone code.
struct StderrLogger {
    start: Instant,
    /// Where the lines go instead of stderr.
    file: Option<Mutex<File>>,
}

impl Log for StderrLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        enabled(metadata.level(), metadata.target(), log::max_level())
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) || is_close_noise(record) {
            return;
        }
        let line = format_line(
            self.start.elapsed().as_secs_f64(),
            record.level(),
            record.target(),
            record.args(),
        );
        // One write per record, so lines from several threads do not mix.
        match &self.file {
            Some(file) => {
                let _ =
                    file.lock().unwrap_or_else(PoisonError::into_inner).write_all(line.as_bytes());
            }
            None => {
                let _ = std::io::stderr().lock().write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {}
}

/// The targets of the emulator and of what it shares: they are short names without a path.
fn is_own(target: &str) -> bool {
    !target.contains("::") && ["app", "core", "audio", "video", "state"].contains(&target)
}

/// Whether a record is written at `max`. The emulator's own targets get the
/// level asked for; libraries (the window, audio and gamepad crates, which
/// log every protocol message at DEBUG) get one level less, so `--log debug`
/// stays readable and `--log trace` still shows everything they have below
/// TRACE.
fn enabled(level: Level, target: &str, max: LevelFilter) -> bool {
    let own = is_own(target);
    let max = match max {
        _ if own => max,
        LevelFilter::Trace => LevelFilter::Debug,
        LevelFilter::Debug => LevelFilter::Info,
        other => other,
    };
    level <= max
}

/// The PulseAudio client reports its own orderly disconnection, when the
/// audio stream is closed at exit, as an error. Real stream errors reach the
/// app through `cpal`'s error callback and are logged there.
fn is_close_noise(record: &Record<'_>) -> bool {
    record.target() == "pulseaudio::client::reactor"
        && record.args().to_string().ends_with("Client disconnected")
}

/// One log line: `[   12.345] INFO  app: text`.
fn format_line(seconds: f64, level: Level, target: &str, args: &std::fmt::Arguments<'_>) -> String {
    format!("[{seconds:9.3}] {level:<5} {target}: {args}\n")
}

/// Installs the logger at `level`. Later calls do nothing.
pub fn init(level: LevelFilter) {
    install(level, None);
}

/// Installs the logger at `level`, writing to `file`. Later calls do nothing.
pub fn init_file(level: LevelFilter, file: File) {
    install(level, Some(file));
}

fn install(level: LevelFilter, file: Option<File>) {
    static LOGGER: OnceLock<StderrLogger> = OnceLock::new();
    let logger =
        LOGGER.get_or_init(|| StderrLogger { start: Instant::now(), file: file.map(Mutex::new) });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libraries_say_one_level_less_than_the_emulator() {
        assert!(enabled(Level::Debug, "app", LevelFilter::Debug));
        assert!(!enabled(Level::Debug, "winit::window", LevelFilter::Debug));
        assert!(enabled(Level::Info, "winit::window", LevelFilter::Debug));
        assert!(!enabled(Level::Error, "app", LevelFilter::Off));
    }

    #[test]
    fn a_line_has_the_time_the_level_and_the_target() {
        let line = format_line(1.5, Level::Info, "app", &format_args!("hello"));
        assert_eq!(line, "[    1.500] INFO  app: hello\n");
    }
}
