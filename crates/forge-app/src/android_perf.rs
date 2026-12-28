//! Android ADPF (`APerformanceHintSession`) and big.LITTLE CPU cluster affinity
//! shared across emuforge standalone apps and developer tools.
//!
//! Mobile ARM64 PowerHAL and EAS schedulers aggressively migrate periodic
//! sleeping 60 Hz emulation threads onto low-frequency efficiency cores unless
//! pinned to the prime cluster and tracked by an ADPF performance hint session.
//! All `APerformanceHint_*` symbols are resolved dynamically via `dlsym` so
//! `minSdkVersion = 30` binaries link cleanly while Android 13+ (API 33+) gets
//! full ADPF work-duration feedback.
#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::ptr;
use std::time::Duration;

/// Opaque Android `APerformanceHintManager` handle.
enum APerformanceHintManager {}
/// Opaque Android `APerformanceHintSession` handle.
enum APerformanceHintSession {}

type GetManagerFn = unsafe extern "C" fn() -> *mut APerformanceHintManager;
type CreateSessionFn = unsafe extern "C" fn(
    *mut APerformanceHintManager,
    *const i32,
    usize,
    i64,
) -> *mut APerformanceHintSession;
type ReportActualFn = unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> c_int;
type CloseSessionFn = unsafe extern "C" fn(*mut APerformanceHintSession);

/// Dynamically loaded Android ADPF function pointers (`libandroid.so`, API 33+).
struct AdpfApi {
    get_manager: GetManagerFn,
    create_session: CreateSessionFn,
    report_actual: ReportActualFn,
    close_session: CloseSessionFn,
    _lib: *mut c_void,
}

impl AdpfApi {
    fn load() -> Option<Self> {
        // SAFETY: `dlopen` with `RTLD_LAZY | RTLD_LOCAL` opens the system `libandroid.so`
        // (or falls back to `RTLD_DEFAULT`) to resolve API 33+ ADPF entry points dynamically.
        let lib = unsafe {
            let handle =
                libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() { libc::RTLD_DEFAULT } else { handle }
        };

        let resolve = |name: &'static CStr| -> *mut c_void {
            // SAFETY: `name` is a valid NUL-terminated C string for a standard NDK symbol in `lib`.
            let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
            if !p.is_null() || lib == libc::RTLD_DEFAULT {
                p
            } else {
                // SAFETY: Fallback lookup in the default global symbol table.
                unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
            }
        };

        let get_manager_p = resolve(c"APerformanceHint_getManager");
        let create_session_p = resolve(c"APerformanceHint_createSession");
        let report_actual_p = resolve(c"APerformanceHint_reportActualWorkDuration");
        let close_session_p = resolve(c"APerformanceHint_closeSession");
        if get_manager_p.is_null()
            || create_session_p.is_null()
            || report_actual_p.is_null()
            || close_session_p.is_null()
        {
            if !lib.is_null() && lib != libc::RTLD_DEFAULT {
                // SAFETY: `lib` was returned by `dlopen` above and is not stored.
                unsafe { libc::dlclose(lib) };
            }
            return None;
        }

        // SAFETY: Each symbol was resolved by its frozen Android NDK `<android/performance_hint.h>`
        // C ABI name and verified non-null above.
        unsafe {
            Some(Self {
                get_manager: std::mem::transmute::<*mut c_void, GetManagerFn>(get_manager_p),
                create_session: std::mem::transmute::<*mut c_void, CreateSessionFn>(
                    create_session_p,
                ),
                report_actual: std::mem::transmute::<*mut c_void, ReportActualFn>(report_actual_p),
                close_session: std::mem::transmute::<*mut c_void, CloseSessionFn>(close_session_p),
                _lib: lib,
            })
        }
    }
}

impl Drop for AdpfApi {
    fn drop(&mut self) {
        if !self._lib.is_null() && self._lib != libc::RTLD_DEFAULT {
            // SAFETY: `self._lib` was opened by `dlopen` in `AdpfApi::load` and is closed only
            // after `AndroidPerfSession::drop` has already closed its `session`.
            unsafe { libc::dlclose(self._lib) };
        }
    }
}

/// Active Android ADPF hint session and prime-core affinity guard for an emulation worker thread.
pub struct AndroidPerfSession {
    session: *mut APerformanceHintSession,
    api: Option<AdpfApi>,
    pinned: bool,
}

// SAFETY: `AndroidPerfSession` is created and owned exclusively by its worker thread.
unsafe impl Send for AndroidPerfSession {}

impl AndroidPerfSession {
    /// Pins the calling thread to the highest-capacity prime CPU cluster, boosts
    /// its scheduler priority (`nice -4`), opens an Android ADPF hint session
    /// with `target_duration_ns` covering the calling thread plus any positive
    /// `extra_tids` (such as a dedicated Vulkan GPU worker thread), and logs one
    /// concise diagnostic line under `tag`.
    #[must_use]
    pub fn enter_prime(
        tag: &str,
        target_duration_ns: i64,
        extra_tids: &[i32],
        extra_info: &str,
    ) -> Self {
        let tid = current_tid();
        let (prime_cpus, metric_label) = discover_prime_cpus();
        let pinned = pin_current_thread(&prime_cpus);
        // SAFETY: `setpriority(PRIO_PROCESS, 0, -4)` adjusts only the calling Linux/Android
        // thread's nice value (best-effort; errors are ignored).
        unsafe {
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, -4);
        }

        let target_ns = target_duration_ns.max(1_000_000);
        let mut api = AdpfApi::load();
        let mut session = ptr::null_mut();
        let mut tids = Vec::with_capacity(1 + extra_tids.len());
        tids.push(tid);
        for &etid in extra_tids {
            if etid > 0 && !tids.contains(&etid) {
                tids.push(etid);
            }
        }
        if let Some(ref loaded) = api {
            // SAFETY: `get_manager` takes no arguments and returns a process-wide handle or null.
            let mgr = unsafe { (loaded.get_manager)() };
            if !mgr.is_null() {
                // SAFETY: `mgr` is non-null and `tids` holds valid thread ids in this process.
                session =
                    unsafe { (loaded.create_session)(mgr, tids.as_ptr(), tids.len(), target_ns) };
            }
        }
        if session.is_null() {
            api = None;
        }
        let adpf_active = !session.is_null();
        let suffix = if extra_info.is_empty() { String::new() } else { format!(" {extra_info}") };
        let msg = format!(
            "[{tag}] android perf: tids={tids:?} pinned={pinned} prime_cpus={prime_cpus:?} ({metric_label}) target_ns={target_ns} adpf={adpf_active}{suffix}"
        );
        log::info!("{msg}");
        android_log_info(tag, &msg);

        Self { session, api, pinned }
    }

    /// Returns `true` when Android ADPF accepted the performance hint session.
    #[must_use]
    pub const fn is_adpf_active(&self) -> bool {
        !self.session.is_null()
    }

    /// Returns `true` when `sched_setaffinity` pinned the thread to the prime cluster.
    #[must_use]
    pub const fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// Reports the actual frame work duration (before inter-frame sleeping) to
    /// Android PowerHAL via ADPF so CPU/GPU clocks stay boosted across sleeps.
    #[inline]
    pub fn report_frame_work(&self, work: Duration) {
        if let Some(ref api) = self.api
            && !self.session.is_null()
        {
            let nanos = work.as_nanos().clamp(1_000_000, 1_000_000_000) as i64;
            // SAFETY: `self.session` is a live `APerformanceHintSession` owned by `self` and
            // `nanos` is strictly positive per `<android/performance_hint.h>`.
            unsafe {
                let _ = (api.report_actual)(self.session, nanos);
            }
        }
    }
}

impl Drop for AndroidPerfSession {
    fn drop(&mut self) {
        if let Some(ref api) = self.api
            && !self.session.is_null()
        {
            // SAFETY: `self.session` was returned by `APerformanceHint_createSession` and is
            // closed exactly once before `AdpfApi` is dropped.
            unsafe { (api.close_session)(self.session) };
            self.session = ptr::null_mut();
        }
    }
}

/// Result of pinning a secondary worker thread (such as a GPU/Vulkan thread) to
/// the Android big/mid performance CPU cluster.
#[derive(Clone, Debug)]
pub struct BigClusterPin {
    /// Linux/Android thread ID (`gettid`) of the calling thread.
    pub tid: i32,
    /// CPU indices in the discovered big/mid cluster.
    pub cpus: Vec<usize>,
    /// Whether `sched_setaffinity` succeeded.
    pub pinned: bool,
}

/// Pins the calling secondary worker thread (for example a dedicated Vulkan GPU
/// thread) to the big/mid CPU cluster (below the prime core, above the little
/// efficiency cores), boosts its priority (`nice -4`), and logs one diagnostic
/// line under `tag`.
#[must_use]
pub fn pin_current_thread_big_cluster(tag: &str, extra_info: &str) -> BigClusterPin {
    let tid = current_tid();
    let (cpus, metric_label) = discover_big_cluster_cpus();
    let pinned = pin_current_thread(&cpus);
    // SAFETY: `setpriority(PRIO_PROCESS, 0, -4)` adjusts only the calling Linux/Android
    // thread's nice value (best-effort; errors are ignored).
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, 0, -4);
    }
    let suffix = if extra_info.is_empty() { String::new() } else { format!(" {extra_info}") };
    let msg = format!(
        "[{tag}] android worker: tid={tid} pinned={pinned} big_cpus={cpus:?} ({metric_label}){suffix}"
    );
    log::info!("{msg}");
    android_log_info(tag, &msg);
    BigClusterPin { tid, cpus, pinned }
}

/// Returns the calling thread's Linux/Android thread ID (`gettid`).
#[must_use]
pub fn current_tid() -> i32 {
    // SAFETY: `SYS_gettid` is a read-only syscall returning the calling thread's Linux TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

fn online_cpu_count() -> usize {
    // SAFETY: `sysconf(_SC_NPROCESSORS_CONF)` queries a read-only kernel constant.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
    usize::try_from(n).ok().filter(|&v| v > 0).unwrap_or(1).min(128)
}

fn read_sysfs_u64(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

/// Discovers the highest-performance prime CPU cluster via `cpu_capacity`,
/// falling back to `cpufreq/cpuinfo_max_freq`, and finally to `ncpus - 1` on
/// `>= 8`-core ARM64 SoCs when Android SELinux blocks sysfs reads.
fn discover_prime_cpus() -> (Vec<usize>, String) {
    let ncpus = online_cpu_count();

    let mut caps: Vec<(usize, u64)> = Vec::new();
    for cpu in 0..ncpus {
        if let Some(cap) = read_sysfs_u64(&format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity"))
        {
            caps.push((cpu, cap));
        }
    }
    if let Some(&(_, max_cap)) = caps.iter().max_by_key(|&&(_, c)| c)
        && caps.iter().any(|&(_, c)| c < max_cap)
    {
        let prime: Vec<usize> =
            caps.into_iter().filter_map(|(cpu, c)| (c == max_cap).then_some(cpu)).collect();
        return (prime, format!("cap={max_cap}"));
    }

    let mut freqs: Vec<(usize, u64)> = Vec::new();
    for cpu in 0..ncpus {
        if let Some(khz) =
            read_sysfs_u64(&format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"))
        {
            freqs.push((cpu, khz));
        }
    }
    if let Some(&(_, max_khz)) = freqs.iter().max_by_key(|&&(_, f)| f)
        && freqs.iter().any(|&(_, f)| f < max_khz)
    {
        let prime: Vec<usize> =
            freqs.into_iter().filter_map(|(cpu, f)| (f == max_khz).then_some(cpu)).collect();
        return (prime, format!("max={max_khz} kHz"));
    }

    if ncpus >= 8 {
        return (vec![ncpus - 1], format!("fallback_top_of_{ncpus}"));
    }

    (Vec::new(), format!("homogeneous_{ncpus}"))
}

/// Discovers the big/mid performance cluster (just below prime, above little)
/// for secondary threads such as a Vulkan GPU worker.
fn discover_big_cluster_cpus() -> (Vec<usize>, String) {
    let ncpus = online_cpu_count();

    let mut caps: Vec<(usize, u64)> = Vec::new();
    for cpu in 0..ncpus {
        if let Some(cap) = read_sysfs_u64(&format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity"))
        {
            caps.push((cpu, cap));
        }
    }
    if let Some(&(_, max_cap)) = caps.iter().max_by_key(|&&(_, c)| c)
        && let Some(&(_, min_cap)) = caps.iter().min_by_key(|&&(_, c)| c)
        && min_cap < max_cap
    {
        let mid_cap = caps.iter().filter(|&&(_, c)| c < max_cap).map(|&(_, c)| c).max();
        let target_cap = mid_cap.filter(|&c| c > min_cap).unwrap_or(max_cap);
        let big: Vec<usize> =
            caps.into_iter().filter_map(|(cpu, c)| (c == target_cap).then_some(cpu)).collect();
        return (big, format!("cap={target_cap}"));
    }

    let mut freqs: Vec<(usize, u64)> = Vec::new();
    for cpu in 0..ncpus {
        if let Some(khz) =
            read_sysfs_u64(&format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"))
        {
            freqs.push((cpu, khz));
        }
    }
    if let Some(&(_, max_khz)) = freqs.iter().max_by_key(|&&(_, f)| f)
        && let Some(&(_, min_khz)) = freqs.iter().min_by_key(|&&(_, f)| f)
        && min_khz < max_khz
    {
        let mid_khz = freqs.iter().filter(|&&(_, f)| f < max_khz).map(|&(_, f)| f).max();
        let target_khz = mid_khz.filter(|&f| f > min_khz).unwrap_or(max_khz);
        let big: Vec<usize> =
            freqs.into_iter().filter_map(|(cpu, f)| (f == target_khz).then_some(cpu)).collect();
        return (big, format!("max={target_khz} kHz"));
    }

    if ncpus >= 8 {
        return ((4..(ncpus - 1)).collect(), format!("fallback_mid_of_{ncpus}"));
    }

    (Vec::new(), format!("homogeneous_{ncpus}"))
}

fn pin_current_thread(cpus: &[usize]) -> bool {
    if cpus.is_empty() {
        return false;
    }
    // SAFETY: `cpu_set_t` is a plain bitset zero-initialized before setting valid CPU indices
    // `< CPU_SETSIZE` and calling `sched_setaffinity(0, ...)` for the calling thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        let mut any = false;
        for &cpu in cpus {
            if cpu < libc::CPU_SETSIZE {
                libc::CPU_SET(cpu, &mut set);
                any = true;
            }
        }
        if !any {
            return false;
        }
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &raw const set) == 0
    }
}

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// Writes one `INFO`-level diagnostic line directly to Android `logcat` under `tag`.
pub fn android_log_info(tag: &str, msg: &str) {
    const ANDROID_LOG_INFO: c_int = 4;
    if let (Ok(c_tag), Ok(text)) = (CString::new(tag), CString::new(msg)) {
        // SAFETY: Both `c_tag` and `text` are valid NUL-terminated C strings passed to Android's
        // standard `liblog` `__android_log_write`.
        unsafe {
            let _ = __android_log_write(ANDROID_LOG_INFO, c_tag.as_ptr(), text.as_ptr());
        }
    }
}
