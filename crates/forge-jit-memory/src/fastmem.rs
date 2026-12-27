//! Hardware fastmem: a 4 GiB virtual address arena with aliased backing regions,
//! per-page alias write protection for zero-check self-modifying code detection,
//! and an async-signal-safe per-thread fault handler that redirects compiled code
//! to an out-of-line slow stub on MMIO or protected-page faults.
//!
//! # Hosts
//! - **macOS on AArch64:** reserves 4 GiB + 64 KiB of `PROT_NONE` virtual space,
//!   allocates canonical read/write backing regions with anonymous `mmap`, and
//!   aliases each region into the arena with `mach_vm_remap(..., copy = false)`.
//!   `mprotect` on an alias changes only the alias's page table entries, leaving
//!   the canonical view always readable and writable for DMA, savestates, and
//!   Rust bus code. Faults arrive as `SIGBUS` or `SIGSEGV` and redirect
//!   `uc_mcontext.__ss.__pc`.
//! - **Linux and Android on x86-64 and AArch64:** backs each region with a
//!   `memfd_create` memory object mapped read/write at its canonical address and
//!   `MAP_SHARED | MAP_FIXED` at each alias offset in the 4 GiB `PROT_NONE`
//!   arena. Faults arrive as `SIGSEGV` and redirect `RIP` (x86-64) or `PC`
//!   (AArch64).
//! - **Elsewhere:** [`FastmemArena::new`] returns [`io::ErrorKind::Unsupported`],
//!   and the recompiler falls back to software address checks.

use std::io;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// Total size of the virtual address arena: 4 GiB plus a 64 KiB guard tail so
/// multi-byte accesses near `0xFFFF_FFFF` always fault inside the arena.
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
const ARENA_SIZE: usize = (1usize << 32) + 65536;

/// Protection level for an alias window or page range inside a [`FastmemArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasProt {
    /// Neither readable nor writable (traps every access).
    None,
    /// Readable only (stores trap for hardware SMC detection).
    ReadOnly,
    /// Readable and writable (fast path).
    ReadWrite,
}

/// One guest virtual alias of a canonical backing region inside a [`FastmemArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArenaAlias {
    /// 32-bit guest virtual address offset from [`FastmemArena::arena_base`].
    pub guest_offset: u32,
    /// Index into the `region_sizes` slice passed to [`FastmemArena::new`].
    pub region_index: usize,
}

/// Information passed to a [`FaultCallback`] when compiled code faults inside
/// an active [`FastmemArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultInfo {
    /// Host instruction pointer (`PC` on AArch64, `RIP` on x86-64) of the
    /// faulting instruction.
    pub pc: usize,
    /// Faulting host virtual address (`si_addr`).
    pub addr: usize,
    /// 32-bit guest address offset (`(addr - arena_base) as u32`).
    pub guest_addr: u32,
}

/// Async-signal-safe callback invoked when compiled code faults inside an active
/// [`FastmemArena`].
///
/// Returning `Some(redirect_pc)` resumes the faulting thread at `redirect_pc` in
/// the exact same host stack frame and register state. Returning `None` chains
/// to the previous signal handler.
///
/// # Safety
/// Invoked inside a Unix signal handler: implementations must be strictly
/// async-signal-safe (no heap allocation, no locks, no panics).
pub type FaultCallback = unsafe fn(ctx: *mut (), info: FaultInfo) -> Option<usize>;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
mod imp {
    use std::cell::Cell;
    use std::io;
    use std::ptr;
    use std::sync::Once;

    use super::{ARENA_SIZE, AliasProt, ArenaAlias, FaultCallback, FaultInfo};

    #[cfg(target_os = "macos")]
    #[allow(non_camel_case_types)]
    mod mach {
        pub type kern_return_t = libc::c_int;
        pub type mach_port_t = libc::c_uint;
        pub type mach_vm_address_t = u64;
        pub type mach_vm_size_t = u64;
        pub type vm_prot_t = libc::c_int;
        pub type vm_inherit_t = libc::c_uint;
        pub type boolean_t = libc::c_int;

        pub const KERN_SUCCESS: kern_return_t = 0;
        pub const VM_FLAGS_FIXED: libc::c_int = 0x0000;
        pub const VM_FLAGS_OVERWRITE: libc::c_int = 0x4000;
        pub const VM_INHERIT_NONE: vm_inherit_t = 2;

        unsafe extern "C" {
            pub static mach_task_self_: mach_port_t;
            pub fn mach_vm_remap(
                target_task: mach_port_t,
                target_address: *mut mach_vm_address_t,
                size: mach_vm_size_t,
                mask: mach_vm_address_t,
                flags: libc::c_int,
                src_task: mach_port_t,
                src_address: mach_vm_address_t,
                copy: boolean_t,
                cur_protection: *mut vm_prot_t,
                max_protection: *mut vm_prot_t,
                inheritance: vm_inherit_t,
            ) -> kern_return_t;
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    struct BackingRegion {
        canonical: *mut u8,
        requested_len: usize,
        mapped_len: usize,
    }

    pub(super) struct ArenaImpl {
        arena: *mut u8,
        page_size: usize,
        regions: Vec<BackingRegion>,
        aliases: Vec<ArenaAlias>,
    }

    // SAFETY: `ArenaImpl` owns its virtual arena and canonical mappings exclusively;
    // safe methods only expose immutable addresses, `mprotect`, or region slices guarded by
    // unique `FastmemArena` / `FastmemRegion` ownership.
    unsafe impl Send for ArenaImpl {}
    // SAFETY: same as `Send`: `FastmemControl` only performs `mprotect` and reads constant metadata,
    // while each `FastmemRegion` uniquely owns its disjoint canonical slice.
    unsafe impl Sync for ArenaImpl {}

    fn prot_to_libc(prot: AliasProt) -> libc::c_int {
        match prot {
            AliasProt::None => libc::PROT_NONE,
            AliasProt::ReadOnly => libc::PROT_READ,
            AliasProt::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
        }
    }

    fn host_page_size() -> usize {
        // SAFETY: `sysconf(_SC_PAGESIZE)` only queries a system constant.
        let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(p).ok().filter(|n| n.is_power_of_two()).unwrap_or(4096)
    }

    impl ArenaImpl {
        pub(super) fn new(region_sizes: &[usize], aliases: &[ArenaAlias]) -> io::Result<Self> {
            let page_size = host_page_size();
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
            // SAFETY: reserves a private `PROT_NONE` 4 GiB + 64 KiB virtual arena.
            let arena =
                unsafe { libc::mmap(ptr::null_mut(), ARENA_SIZE, libc::PROT_NONE, flags, -1, 0) };
            if arena == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let arena = arena.cast::<u8>();

            let mut out = Self {
                arena,
                page_size,
                regions: Vec::with_capacity(region_sizes.len()),
                aliases: Vec::with_capacity(aliases.len()),
            };

            #[cfg(any(target_os = "linux", target_os = "android"))]
            let mut fds: Vec<OwnedFd> = Vec::with_capacity(region_sizes.len());

            for &req_len in region_sizes {
                let mapped_len = req_len
                    .max(1)
                    .checked_next_multiple_of(page_size)
                    .ok_or(io::ErrorKind::InvalidInput)?;

                #[cfg(target_os = "macos")]
                let canonical = {
                    // SAFETY: fresh private anonymous RW mapping for the canonical backing.
                    let p = unsafe {
                        libc::mmap(
                            ptr::null_mut(),
                            mapped_len,
                            libc::PROT_READ | libc::PROT_WRITE,
                            libc::MAP_PRIVATE | libc::MAP_ANON,
                            -1,
                            0,
                        )
                    };
                    if p == libc::MAP_FAILED {
                        return Err(io::Error::last_os_error());
                    }
                    p.cast::<u8>()
                };

                #[cfg(any(target_os = "linux", target_os = "android"))]
                let canonical = {
                    let size = libc::off_t::try_from(mapped_len)
                        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
                    // SAFETY: valid NUL-terminated name passed to `memfd_create`.
                    let fd =
                        unsafe { libc::memfd_create(c"forge-fastmem".as_ptr(), libc::MFD_CLOEXEC) };
                    if fd < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    // SAFETY: `fd` is newly created and exclusively owned here.
                    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                    // SAFETY: `owned` is a valid open memfd descriptor.
                    if unsafe { libc::ftruncate(owned.as_raw_fd(), size) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    // SAFETY: shared RW canonical mapping of the memfd backing object.
                    let p = unsafe {
                        libc::mmap(
                            ptr::null_mut(),
                            mapped_len,
                            libc::PROT_READ | libc::PROT_WRITE,
                            libc::MAP_SHARED,
                            owned.as_raw_fd(),
                            0,
                        )
                    };
                    if p == libc::MAP_FAILED {
                        return Err(io::Error::last_os_error());
                    }
                    fds.push(owned);
                    p.cast::<u8>()
                };

                out.regions.push(BackingRegion { canonical, requested_len: req_len, mapped_len });
            }

            for &alias in aliases {
                let Some(reg) = out.regions.get(alias.region_index) else {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                };
                let guest_off = alias.guest_offset as usize;
                if !guest_off.is_multiple_of(page_size)
                    || guest_off.checked_add(reg.mapped_len).is_none_or(|e| e > (1usize << 32))
                {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }

                #[cfg(target_os = "macos")]
                {
                    let mut dst = (out.arena as usize + guest_off) as mach::mach_vm_address_t;
                    let mut cur_prot: mach::vm_prot_t = 0;
                    let mut max_prot: mach::vm_prot_t = 0;
                    // SAFETY: `dst` lies strictly inside the reserved `PROT_NONE` 4 GiB arena,
                    // `reg.canonical` is a valid `reg.mapped_len` anonymous mapping, and
                    // `copy = 0` shares the exact same physical pages with independent PTE protections.
                    let kr = unsafe {
                        mach::mach_vm_remap(
                            mach::mach_task_self_,
                            &raw mut dst,
                            reg.mapped_len as mach::mach_vm_size_t,
                            0,
                            mach::VM_FLAGS_FIXED | mach::VM_FLAGS_OVERWRITE,
                            mach::mach_task_self_,
                            reg.canonical as usize as mach::mach_vm_address_t,
                            0,
                            &raw mut cur_prot,
                            &raw mut max_prot,
                            mach::VM_INHERIT_NONE,
                        )
                    };
                    if kr != mach::KERN_SUCCESS {
                        return Err(io::Error::other(format!("mach_vm_remap failed: {kr}")));
                    }
                }

                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    let dst = out.arena.wrapping_add(guest_off).cast();
                    let fd = fds[alias.region_index].as_raw_fd();
                    // SAFETY: `dst` lies strictly inside the reserved `PROT_NONE` 4 GiB arena
                    // and `MAP_FIXED | MAP_SHARED` aliases the memfd backing object there.
                    let mapped = unsafe {
                        libc::mmap(
                            dst,
                            reg.mapped_len,
                            libc::PROT_READ | libc::PROT_WRITE,
                            libc::MAP_SHARED | libc::MAP_FIXED,
                            fd,
                            0,
                        )
                    };
                    if mapped == libc::MAP_FAILED {
                        return Err(io::Error::last_os_error());
                    }
                }

                out.aliases.push(alias);
            }

            Ok(out)
        }

        #[inline]
        pub(super) const fn arena_base(&self) -> *mut u8 {
            self.arena
        }

        #[inline]
        pub(super) const fn page_size(&self) -> usize {
            self.page_size
        }

        #[inline]
        pub(super) fn region_count(&self) -> usize {
            self.regions.len()
        }

        #[inline]
        pub(super) fn region(&self, index: usize) -> &[u8] {
            let r = &self.regions[index];
            // SAFETY: `r.canonical` is valid RW memory of at least `r.requested_len` bytes
            // for the lifetime of `self`.
            unsafe { std::slice::from_raw_parts(r.canonical, r.requested_len) }
        }

        #[inline]
        pub(super) fn region_ptr_len(&self, index: usize) -> (*mut u8, usize) {
            let r = &self.regions[index];
            (r.canonical, r.requested_len)
        }

        pub(super) fn protect_alias(
            &self,
            guest_offset: u32,
            len: usize,
            prot: AliasProt,
        ) -> io::Result<()> {
            if len == 0 {
                return Ok(());
            }
            let start = (guest_offset as usize) & !(self.page_size - 1);
            let end = (guest_offset as usize)
                .checked_add(len)
                .ok_or(io::ErrorKind::InvalidInput)?
                .next_multiple_of(self.page_size);
            if end > (1usize << 32) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let ptr = self.arena.wrapping_add(start).cast();
            // SAFETY: `[start, end)` lies strictly inside the owned 4 GiB arena.
            if unsafe { libc::mprotect(ptr, end - start, prot_to_libc(prot)) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn protect_region_aliases(
            &self,
            region_index: usize,
            offset: usize,
            len: usize,
            prot: AliasProt,
        ) -> io::Result<()> {
            if len == 0 {
                return Ok(());
            }
            let Some(reg) = self.regions.get(region_index) else {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            };
            let start = offset & !(self.page_size - 1);
            let end = offset
                .checked_add(len)
                .ok_or(io::ErrorKind::InvalidInput)?
                .next_multiple_of(self.page_size)
                .min(reg.mapped_len);
            if start >= end {
                return Ok(());
            }
            let c_prot = prot_to_libc(prot);
            for &alias in &self.aliases {
                if alias.region_index != region_index {
                    continue;
                }
                let ptr = self.arena.wrapping_add(alias.guest_offset as usize + start).cast();
                // SAFETY: `alias.guest_offset + [start, end)` lies strictly inside the owned
                // alias window in the 4 GiB arena, and never touches the canonical view.
                if unsafe { libc::mprotect(ptr, end - start, c_prot) } != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
    }

    impl Drop for ArenaImpl {
        fn drop(&mut self) {
            // SAFETY: unmaps the exact 4 GiB arena and canonical mappings owned by `self`.
            unsafe {
                libc::munmap(self.arena.cast(), ARENA_SIZE);
                for reg in &self.regions {
                    libc::munmap(reg.canonical.cast(), reg.mapped_len);
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct ActiveHandler {
        arena_base: usize,
        callback: FaultCallback,
        ctx: *mut (),
    }

    thread_local! {
        static ACTIVE_HANDLER: Cell<Option<ActiveHandler>> = const { Cell::new(None) };
    }

    static INSTALL_ONCE: Once = Once::new();
    // SAFETY: `libc::sigaction` is a plain C struct initialized before `INSTALL_ONCE` publishes it.
    static mut PREV_SIGSEGV: libc::sigaction = unsafe { std::mem::zeroed() };
    #[cfg(target_os = "macos")]
    // SAFETY: `libc::sigaction` is a plain C struct initialized before `INSTALL_ONCE` publishes it.
    static mut PREV_SIGBUS: libc::sigaction = unsafe { std::mem::zeroed() };

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    unsafe fn get_pc(uctx: *mut libc::c_void) -> usize {
        // SAFETY: macOS `SA_SIGINFO` delivers a valid `*mut libc::ucontext_t` with non-null `uc_mcontext`.
        unsafe {
            let uc = &*(uctx.cast::<libc::ucontext_t>());
            (*uc.uc_mcontext).__ss.__pc as usize
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    unsafe fn set_pc(uctx: *mut libc::c_void, pc: usize) {
        // SAFETY: macOS `SA_SIGINFO` delivers a valid writable `*mut libc::ucontext_t`.
        unsafe {
            let uc = &mut *(uctx.cast::<libc::ucontext_t>());
            (*uc.uc_mcontext).__ss.__pc = pc as u64;
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
    unsafe fn get_pc(uctx: *mut libc::c_void) -> usize {
        // SAFETY: Linux/Android `SA_SIGINFO` delivers a valid `*mut libc::ucontext_t`.
        unsafe {
            let uc = &*(uctx.cast::<libc::ucontext_t>());
            uc.uc_mcontext.pc as usize
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
    unsafe fn set_pc(uctx: *mut libc::c_void, pc: usize) {
        // SAFETY: Linux/Android `SA_SIGINFO` delivers a valid writable `*mut libc::ucontext_t`.
        unsafe {
            let uc = &mut *(uctx.cast::<libc::ucontext_t>());
            uc.uc_mcontext.pc = pc as u64;
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "x86_64"))]
    unsafe fn get_pc(uctx: *mut libc::c_void) -> usize {
        // SAFETY: Linux/Android `SA_SIGINFO` delivers a valid `*mut libc::ucontext_t`.
        unsafe {
            let uc = &*(uctx.cast::<libc::ucontext_t>());
            uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "x86_64"))]
    unsafe fn set_pc(uctx: *mut libc::c_void, pc: usize) {
        // SAFETY: Linux/Android `SA_SIGINFO` delivers a valid writable `*mut libc::ucontext_t`.
        unsafe {
            let uc = &mut *(uctx.cast::<libc::ucontext_t>());
            uc.uc_mcontext.gregs[libc::REG_RIP as usize] = pc as i64;
        }
    }

    unsafe extern "C" fn signal_handler(
        sig: libc::c_int,
        info: *mut libc::siginfo_t,
        uctx: *mut libc::c_void,
    ) {
        if !info.is_null() && !uctx.is_null() {
            // SAFETY: `info` is non-null and provided by the kernel for `SA_SIGINFO`.
            let addr = unsafe { (*info).si_addr() as usize };
            if let Some(active) = ACTIVE_HANDLER.with(Cell::get) {
                let end = active.arena_base.saturating_add(ARENA_SIZE);
                if addr >= active.arena_base && addr < end {
                    // SAFETY: `uctx` is a valid kernel signal context.
                    let pc = unsafe { get_pc(uctx) };
                    let guest_addr = (addr - active.arena_base) as u32;
                    let fi = FaultInfo { pc, addr, guest_addr };
                    // SAFETY: caller registered `active.callback` and `active.ctx` for the
                    // duration of `FastmemGuard`.
                    if let Some(redirect) = unsafe { (active.callback)(active.ctx, fi) } {
                        // SAFETY: `uctx` is a valid writable kernel signal context.
                        unsafe { set_pc(uctx, redirect) };
                        return;
                    }
                }
            }
        }

        // Chain to previous handler or restore default disposition so real crashes behave normally.
        // SAFETY: `PREV_SIGSEGV` / `PREV_SIGBUS` are written once inside `INSTALL_ONCE` before
        // this handler is registered.
        let prev = unsafe {
            #[cfg(target_os = "macos")]
            if sig == libc::SIGBUS {
                PREV_SIGBUS
            } else {
                PREV_SIGSEGV
            }
            #[cfg(not(target_os = "macos"))]
            PREV_SIGSEGV
        };
        if (prev.sa_flags & libc::SA_SIGINFO) != 0 {
            let f = prev.sa_sigaction;
            if f != 0 && f != libc::SIG_DFL && f != libc::SIG_IGN {
                // SAFETY: `f` is the previous `SA_SIGINFO` handler pointer saved by `sigaction`.
                let func: unsafe extern "C" fn(
                    libc::c_int,
                    *mut libc::siginfo_t,
                    *mut libc::c_void,
                ) = unsafe { std::mem::transmute(f) };
                // SAFETY: forwarding the kernel's original signal arguments.
                unsafe { func(sig, info, uctx) };
                return;
            }
        } else {
            let f = prev.sa_sigaction;
            if f == libc::SIG_IGN {
                return;
            }
            if f != 0 && f != libc::SIG_DFL {
                // SAFETY: `f` is the previous non-SA_SIGINFO handler pointer saved by `sigaction`.
                let func: unsafe extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(f) };
                // SAFETY: forwarding the signal number.
                unsafe { func(sig) };
                return;
            }
        }

        // Restore default handler and re-raise so the OS generates the normal crash signal.
        // SAFETY: standard POSIX default signal restoration inside a synchronous fault handler.
        unsafe {
            let mut dfl: libc::sigaction = std::mem::zeroed();
            dfl.sa_sigaction = libc::SIG_DFL;
            libc::sigaction(sig, &raw const dfl, ptr::null_mut());
            libc::raise(sig);
        }
    }

    fn ensure_signal_handler_installed() {
        INSTALL_ONCE.call_once(|| {
            // SAFETY: installs our `SA_SIGINFO` fault handler once and records the previous
            // dispositions in `PREV_SIGSEGV` (and `PREV_SIGBUS` on macOS).
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = signal_handler as *const () as usize;
                sa.sa_flags = libc::SA_SIGINFO;
                libc::sigemptyset(&raw mut sa.sa_mask);
                libc::sigaction(libc::SIGSEGV, &raw const sa, &raw mut PREV_SIGSEGV);
                #[cfg(target_os = "macos")]
                libc::sigaction(libc::SIGBUS, &raw const sa, &raw mut PREV_SIGBUS);
            }
        });
    }

    pub(super) struct GuardImpl {
        prev: Option<ActiveHandler>,
    }

    impl GuardImpl {
        pub(super) unsafe fn enter(
            arena_base: *mut u8,
            callback: FaultCallback,
            ctx: *mut (),
        ) -> io::Result<Self> {
            ensure_signal_handler_installed();
            let next = ActiveHandler { arena_base: arena_base as usize, callback, ctx };
            let prev = ACTIVE_HANDLER.with(|slot| slot.replace(Some(next)));
            Ok(Self { prev })
        }
    }

    impl Drop for GuardImpl {
        fn drop(&mut self) {
            ACTIVE_HANDLER.with(|slot| slot.set(self.prev));
        }
    }
}

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
mod imp {
    use std::io;

    use super::{AliasProt, ArenaAlias, FaultCallback};

    pub(super) struct ArenaImpl;

    impl ArenaImpl {
        pub(super) fn new(_region_sizes: &[usize], _aliases: &[ArenaAlias]) -> io::Result<Self> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        pub(super) const fn arena_base(&self) -> *mut u8 {
            std::ptr::null_mut()
        }
        pub(super) const fn page_size(&self) -> usize {
            4096
        }
        pub(super) fn region_count(&self) -> usize {
            0
        }
        pub(super) fn region(&self, _index: usize) -> &[u8] {
            &[]
        }
        pub(super) fn region_ptr_len(&self, _index: usize) -> (*mut u8, usize) {
            (std::ptr::null_mut(), 0)
        }
        pub(super) fn protect_alias(
            &self,
            _guest_offset: u32,
            _len: usize,
            _prot: AliasProt,
        ) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        pub(super) fn protect_region_aliases(
            &self,
            _region_index: usize,
            _offset: usize,
            _len: usize,
            _prot: AliasProt,
        ) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    pub(super) struct GuardImpl;

    impl GuardImpl {
        pub(super) unsafe fn enter(
            _arena_base: *mut u8,
            _callback: FaultCallback,
            _ctx: *mut (),
        ) -> io::Result<Self> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

/// A 4 GiB hardware fastmem virtual address arena with canonical RW backing
/// regions and one or more aliased guest virtual windows.
pub struct FastmemArena {
    inner: Arc<imp::ArenaImpl>,
}

/// Shared, sendable control handle for a [`FastmemArena`] split via
/// [`FastmemArena::into_parts`]. Provides `arena_base`, `page_size`, and
/// alias `mprotect` operations while each canonical backing region is owned
/// independently as a [`FastmemRegion`].
#[derive(Clone)]
pub struct FastmemControl {
    inner: Arc<imp::ArenaImpl>,
}

// SAFETY: `ArenaImpl` only exposes immutable pointers and OS `mprotect` calls
// through `FastmemControl`; no mutable canonical slice is accessed through it.
unsafe impl Sync for FastmemControl {}

/// Exclusive owner of one canonical RW backing region inside a split
/// [`FastmemArena`]. Dereferences to `&[u8]` / `&mut [u8]` and remains
/// readable and writable even while arena alias pages are write-protected.
pub struct FastmemRegion {
    inner: Arc<imp::ArenaImpl>,
    index: usize,
}

// SAFETY: Each `FastmemRegion` uniquely owns its disjoint canonical backing
// mapping (`index`) for the lifetime of the handle.
unsafe impl Send for FastmemRegion {}

impl Deref for FastmemRegion {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.inner.region(self.index)
    }
}

impl DerefMut for FastmemRegion {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        let (ptr, len) = self.inner.region_ptr_len(self.index);
        if len == 0 {
            return &mut [];
        }
        // SAFETY: `FastmemRegion` was created by `FastmemArena::into_parts`, which
        // hands out at most one `FastmemRegion` per distinct `index`, and each
        // canonical region is a disjoint OS mapping.
        unsafe { std::slice::from_raw_parts_mut(ptr, len) }
    }
}

impl FastmemControl {
    /// Base host virtual address of the 4 GiB arena.
    #[inline]
    #[must_use]
    pub fn arena_base(&self) -> *mut u8 {
        self.inner.arena_base()
    }

    /// Host virtual memory page size in bytes.
    #[inline]
    #[must_use]
    pub fn page_size(&self) -> usize {
        self.inner.page_size()
    }

    /// Changes the virtual memory protection of `[guest_offset, guest_offset + len)`
    /// inside the 4 GiB arena (rounded out to host page boundaries).
    ///
    /// # Errors
    /// Returns an OS error if `mprotect` fails or if the range exceeds 4 GiB.
    pub fn protect_alias(&self, guest_offset: u32, len: usize, prot: AliasProt) -> io::Result<()> {
        self.inner.protect_alias(guest_offset, len, prot)
    }

    /// Changes the virtual memory protection of every arena alias of backing
    /// region `region_index` covering `[offset, offset + len)` (rounded out to
    /// host page boundaries), leaving the canonical backing view read/write.
    ///
    /// # Errors
    /// Returns an OS error if `mprotect` fails or if `region_index` is invalid.
    pub fn protect_region_aliases(
        &self,
        region_index: usize,
        offset: usize,
        len: usize,
        prot: AliasProt,
    ) -> io::Result<()> {
        self.inner.protect_region_aliases(region_index, offset, len, prot)
    }
}

impl FastmemArena {
    /// Creates a new 4 GiB fastmem arena with canonical backing regions sized by
    /// `region_sizes` and mapped at each offset listed in `aliases`.
    ///
    /// # Errors
    /// Returns [`io::ErrorKind::Unsupported`] on hosts without fastmem support,
    /// [`io::ErrorKind::InvalidInput`] if an alias offset is misaligned or out of
    /// bounds, or an OS error if virtual memory allocation fails.
    pub fn new(region_sizes: &[usize], aliases: &[ArenaAlias]) -> io::Result<Self> {
        Ok(Self { inner: Arc::new(imp::ArenaImpl::new(region_sizes, aliases)?) })
    }

    /// Splits this arena into a shared [`FastmemControl`] handle and one
    /// uniquely owned [`FastmemRegion`] per backing region so callers can borrow
    /// multiple regions mutably at the same time (e.g., main RAM and scratchpad).
    #[must_use]
    pub fn into_parts(self) -> (FastmemControl, Vec<FastmemRegion>) {
        let count = self.inner.region_count();
        let mut regions = Vec::with_capacity(count);
        for index in 0..count {
            regions.push(FastmemRegion { inner: Arc::clone(&self.inner), index });
        }
        (FastmemControl { inner: self.inner }, regions)
    }

    /// Base host virtual address of the 4 GiB arena.
    #[inline]
    #[must_use]
    pub fn arena_base(&self) -> *mut u8 {
        self.inner.arena_base()
    }

    /// Host virtual memory page size in bytes (e.g., 4096 on Linux, 16384 on
    /// Apple Silicon macOS).
    #[inline]
    #[must_use]
    pub fn page_size(&self) -> usize {
        self.inner.page_size()
    }

    /// Immutable slice of canonical backing region `index` (always readable).
    #[inline]
    #[must_use]
    pub fn region(&self, index: usize) -> &[u8] {
        self.inner.region(index)
    }

    /// Mutable slice of canonical backing region `index` (always readable and
    /// writable even when arena alias pages are write-protected).
    #[inline]
    #[must_use]
    pub fn region_mut(&mut self, index: usize) -> &mut [u8] {
        let (ptr, len) = self.inner.region_ptr_len(index);
        if len == 0 {
            return &mut [];
        }
        // SAFETY: `&mut self` has unique ownership of `self.inner` (only `into_parts`
        // clones the `Arc`).
        unsafe { std::slice::from_raw_parts_mut(ptr, len) }
    }

    /// Changes the virtual memory protection of `[guest_offset, guest_offset + len)`
    /// inside the 4 GiB arena (rounded out to host page boundaries).
    ///
    /// # Errors
    /// Returns an OS error if `mprotect` fails or if the range exceeds 4 GiB.
    pub fn protect_alias(&self, guest_offset: u32, len: usize, prot: AliasProt) -> io::Result<()> {
        self.inner.protect_alias(guest_offset, len, prot)
    }

    /// Changes the virtual memory protection of every arena alias of backing
    /// region `region_index` covering `[offset, offset + len)` (rounded out to
    /// host page boundaries), leaving the canonical backing view read/write.
    ///
    /// # Errors
    /// Returns an OS error if `mprotect` fails or if `region_index` is invalid.
    pub fn protect_region_aliases(
        &self,
        region_index: usize,
        offset: usize,
        len: usize,
        prot: AliasProt,
    ) -> io::Result<()> {
        self.inner.protect_region_aliases(region_index, offset, len, prot)
    }
}

/// RAII guard that activates a thread-local fastmem fault handler for the
/// duration of one compiled JIT execution slice.
pub struct FastmemGuard {
    _inner: imp::GuardImpl,
}

impl FastmemGuard {
    /// Installs the process signal handler (once) and activates `callback` for
    /// faults inside `[arena_base, arena_base + 4 GiB + 64 KiB)` on the current
    /// thread until the returned guard is dropped.
    ///
    /// # Safety
    /// `callback` must be async-signal-safe, `ctx` must remain valid for the
    /// entire lifetime of the returned [`FastmemGuard`], and any `redirect_pc`
    /// returned by `callback` must be a valid executable instruction address in
    /// the current host stack frame.
    ///
    /// # Errors
    /// Returns [`io::ErrorKind::Unsupported`] on hosts without fastmem support.
    pub unsafe fn enter(
        arena_base: *mut u8,
        callback: FaultCallback,
        ctx: *mut (),
    ) -> io::Result<Self> {
        // SAFETY: invariants are upheld by the caller.
        let inner = unsafe { imp::GuardImpl::enter(arena_base, callback, ctx)? };
        Ok(Self { _inner: inner })
    }
}
