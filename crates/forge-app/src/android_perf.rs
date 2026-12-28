//! **Performance hints on Android** (ADPF): the system is told which threads make a frame, how
//! long a frame may take, and how long the last one took. It raises the clock when frames come
//! too late, and lets it fall when they are done early.
//!
//! Without them, a thread that works for a few milliseconds and then sleeps looks idle, and can
//! end up on a slow core at a low clock. No thread is bound to a core here: threads inherit such a
//! binding from the thread that starts them, so an emulator's helpers would share one core.
//!
//! `forge-app` gives the hints for a console that it steps. A console that runs by itself
//! ([`Pace::Own`](crate::standalone::Pace::Own)) knows its own threads: it makes a [`PerfHints`] when it
//! can time a frame's work, or a [`ThreadHints`] when its threads do not work in frames.
//!
//! The functions came with Android 13, so they are looked up when the app runs. For comparisons,
//! `adb shell setprop debug.emuforge.hints 0` turns the hints off for games started after it.
#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `APerformanceHintManager`.
enum Manager {}
/// `APerformanceHintSession`.
enum Session {}

type GetManager = unsafe extern "C" fn() -> *mut Manager;
type Create = unsafe extern "C" fn(*mut Manager, *const i32, usize, i64) -> *mut Session;
type SetTime = unsafe extern "C" fn(*mut Session, i64) -> c_int;
type Close = unsafe extern "C" fn(*mut Session);

/// The functions of `<android/performance_hint.h>`.
struct Api {
    manager: GetManager,
    create: Create,
    target: SetTime,
    report: SetTime,
    close: Close,
}

/// The functions, if this Android has them. The library stays loaded for as long as the process.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: the name is a C string, and the system's library has no unusual constructors.
        let library = unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW) };
        if library.is_null() {
            return None;
        }
        macro_rules! find {
            ($name:literal, $type:ty) => {{
                // SAFETY: the library is open, and the name is a C string.
                let at = unsafe { libc::dlsym(library, $name.as_ptr()) };
                if at.is_null() {
                    return None;
                }
                // SAFETY: the type is the one that the NDK declares.
                unsafe { std::mem::transmute::<*mut c_void, $type>(at) }
            }};
        }
        Some(Api {
            manager: find!(c"APerformanceHint_getManager", GetManager),
            create: find!(c"APerformanceHint_createSession", Create),
            target: find!(c"APerformanceHint_updateTargetWorkDuration", SetTime),
            report: find!(c"APerformanceHint_reportActualWorkDuration", SetTime),
            close: find!(c"APerformanceHint_closeSession", Close),
        })
    })
    .as_ref()
}

/// Whether a developer turned the hints off, with the system property `debug.emuforge.hints`.
fn turned_off() -> bool {
    const NAME: &CStr = c"debug.emuforge.hints";
    let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: the name is a C string, and `value` has the size that the function writes at most.
    let length = unsafe { libc::__system_property_get(NAME.as_ptr(), value.as_mut_ptr()) };
    length == 1 && value[0] == b'0' as c_char
}

/// A length of time as the system takes it: whole nanoseconds, more than none.
fn nanoseconds(time: Duration) -> i64 {
    i64::try_from(time.as_nanos()).unwrap_or(i64::MAX).max(1)
}

/// **The hints for the threads that make a console's frames.** Dropped, it asks for nothing: drop
/// it while the game is paused.
pub struct PerfHints {
    api: &'static Api,
    session: NonNull<Session>,
    threads: Vec<i32>,
    target: Duration,
}

// SAFETY: the system's session belongs to the process and not to a thread, and `&mut` or ownership
// is needed for every call.
unsafe impl Send for PerfHints {}

impl PerfHints {
    /// Hints for these threads of this process ([`current_thread`]), whose frame may take `target`.
    /// `None` when Android is older than 13, the device has no hints, or they are turned off.
    #[must_use]
    pub fn new(target: Duration, threads: &[i32]) -> Option<Self> {
        if turned_off() {
            log::info!(target: "app", "performance hints: turned off");
            return None;
        }
        let api = api()?;
        let session = create(api, target, threads)?;
        log::info!(target: "app", "performance hints: threads {threads:?}, {target:?} a frame");
        Some(Self { api, session, threads: threads.to_vec(), target })
    }

    /// Adds a thread that was started later. When the system does not take it, the others keep
    /// their hints, and this says `false`.
    pub fn add_thread(&mut self, thread: i32) -> bool {
        if self.threads.contains(&thread) {
            return true;
        }
        let mut threads = self.threads.clone();
        threads.push(thread);
        // Android 14 can change a session's threads; a new session works on 13 too.
        let Some(session) = create(self.api, self.target, &threads) else { return false };
        // SAFETY: the old session is open, and is replaced here.
        unsafe { (self.api.close)(self.session.as_ptr()) };
        self.session = session;
        self.threads = threads;
        log::info!(target: "app", "performance hints: thread {thread} too");
        true
    }

    /// Says how long the last frame's work took, **without the wait for the next frame or for the
    /// screen**, and how long a frame may take, which can change with the game.
    pub fn frame(&mut self, work: Duration, target: Duration) {
        // SAFETY: the session is open, and both times are more than 0.
        unsafe {
            if target != self.target {
                self.target = target;
                (self.api.target)(self.session.as_ptr(), nanoseconds(target));
            }
            (self.api.report)(self.session.as_ptr(), nanoseconds(work));
        }
    }
}

impl Drop for PerfHints {
    fn drop(&mut self) {
        // SAFETY: the session is open, and nothing uses it after this.
        unsafe { (self.api.close)(self.session.as_ptr()) };
    }
}

fn create(api: &Api, target: Duration, threads: &[i32]) -> Option<NonNull<Session>> {
    // SAFETY: the manager is the process's own or null, and the threads are read during the call.
    let session = unsafe {
        let manager = (api.manager)();
        if manager.is_null() {
            ptr::null_mut()
        } else {
            (api.create)(manager, threads.as_ptr(), threads.len(), nanoseconds(target))
        }
    };
    if session.is_null() {
        log::info!(target: "app", "performance hints: the system gives none");
    }
    NonNull::new(session)
}

/// The calling thread, as [`PerfHints`] names it.
#[must_use]
pub fn current_thread() -> i32 {
    // SAFETY: it only gives a number.
    unsafe { libc::gettid() }
}

/// This process's threads with these names, for [`PerfHints::add_thread`]: a console's helpers can
/// start late. The system keeps the first 15 bytes of a name.
#[must_use]
pub fn threads_named(names: &[&str]) -> Vec<i32> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
    let named = |comm: &str| {
        names.iter().any(|name| comm.as_bytes() == &name.as_bytes()[..name.len().min(15)])
    };
    tasks
        .flatten()
        .filter(|task| {
            std::fs::read_to_string(task.path().join("comm"))
                .is_ok_and(|comm| named(comm.trim_end()))
        })
        .filter_map(|task| task.file_name().to_str()?.parse().ok())
        .collect()
}

/// The time that a thread of this process ran on a core so far.
fn time_run(thread: i32) -> Option<Duration> {
    // Linux's number for the clock of a thread (`CPUCLOCK_PERTHREAD | CPUCLOCK_SCHED`).
    let clock = (!thread << 3) | 6;
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: it only writes `time`, and fails for a thread that is gone.
    let read = unsafe { libc::clock_gettime(clock, &raw mut time) } == 0;
    read.then(|| Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
}

/// **The hints for a console whose threads run side by side and not in frames.** The busiest one
/// decides: it is to have a fifth of its time to spare.
pub struct ThreadHints {
    names: &'static [&'static str],
    hints: Option<PerfHints>,
    /// Each thread, and the time that it had run.
    threads: Vec<(i32, Duration)>,
    since: Option<Instant>,
    frames: u32,
}

impl ThreadHints {
    /// How many frames go by until threads that started late are looked for again.
    const LOOK: u32 = 120;

    /// For the threads with these names, once they run.
    #[must_use]
    pub const fn new(names: &'static [&'static str]) -> Self {
        Self { names, hints: None, threads: Vec::new(), since: None, frames: 0 }
    }

    /// The app asked for a picture, while the game runs. Frames of the console take `target`.
    pub fn frame(&mut self, target: Duration) {
        let Some(since) = self.since else {
            self.since = Some(Instant::now());
            return;
        };
        let passed = since.elapsed();
        if passed < target {
            return;
        }
        self.since = Some(Instant::now());
        if self.frames.is_multiple_of(Self::LOOK) {
            self.look(target);
        }
        self.frames = self.frames.wrapping_add(1);
        let mut most = Duration::ZERO;
        self.threads.retain_mut(|(thread, before)| {
            let Some(now) = time_run(*thread) else { return false };
            most = most.max(now.saturating_sub(*before));
            *before = now;
            true
        });
        if let Some(hints) = &mut self.hints {
            hints.frame(work(most, passed, target), target);
        }
    }

    /// The game does not run now.
    pub fn rest(&mut self) {
        *self = Self::new(self.names);
    }

    fn look(&mut self, target: Duration) {
        for thread in threads_named(self.names) {
            if self.threads.iter().any(|&(known, _)| known == thread) {
                continue;
            }
            let taken = match &mut self.hints {
                Some(hints) => hints.add_thread(thread),
                None => {
                    self.hints = PerfHints::new(target, &[thread]);
                    self.hints.is_some()
                }
            };
            if taken && let Some(time) = time_run(thread) {
                self.threads.push((thread, time));
            }
        }
    }
}

/// What the system is told of a thread that ran for `ran` of the time that `passed`: more than
/// `target` when it had less than a fifth to spare.
fn work(ran: Duration, passed: Duration, target: Duration) -> Duration {
    const BUSY: f64 = 0.8;
    target.mul_f64((ran.as_secs_f64() / passed.as_secs_f64().max(1e-9)).min(1.0) / BUSY)
}

/// **The hints for a console whose frames one thread makes.** `forge-app` has it for a console that
/// it steps.
#[derive(Default)]
pub struct Stepped {
    hints: Option<PerfHints>,
    /// Whether the hints were asked for since the game last went on.
    asked: bool,
    /// The work of the frames since the last [`Stepped::work`], and how many there were.
    work: (Duration, u32),
}

impl Stepped {
    /// A frame was made on this thread, and may take `target`.
    pub fn frame(&mut self, work: Duration, target: Duration) {
        if !self.asked {
            self.asked = true;
            self.hints = PerfHints::new(target, &[current_thread()]);
        }
        if let Some(hints) = &mut self.hints {
            hints.frame(work, target);
        }
        self.work.0 += work;
        self.work.1 += 1;
    }

    /// The game does not run now.
    pub fn rest(&mut self) {
        *self = Self::default();
    }

    /// How long a frame's work took on average since the last call.
    pub(crate) fn work(&mut self) -> Duration {
        let (work, frames) = std::mem::take(&mut self.work);
        work / frames.max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_thread_asks_for_more_and_an_idle_one_for_less() {
        let frame = Duration::from_millis(16);
        let (busy, idle) = (current_thread(), time_run(1 << 28));
        assert!(idle.is_none(), "there is no such thread");
        let before = time_run(busy).expect("this thread runs");
        let began = Instant::now();
        while began.elapsed() < frame * 4 {
            std::hint::spin_loop();
        }
        let ran = time_run(busy).expect("this thread runs") - before;
        assert!(ran > frame, "{ran:?} of {:?}", frame * 4);
        assert!(work(frame * 4, frame * 4, frame) > frame);
        assert!(work(frame, frame * 4, frame) < frame / 2);
    }
}
