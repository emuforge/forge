//! **Memory for the code that a recompiler makes while it runs:** one region, reserved once, that
//! is filled from its start. The code is written through one address and run from another, so
//! that no page is ever writable and executable at once, and what is written is made visible to
//! instruction fetch before its address is given out.
//!
//! # Hosts
//! - **Linux and Android, on x86-64 and AArch64:** one memory object (`memfd_create`) is mapped
//!   twice, writable at one address and executable at another. Android, and some Linux systems,
//!   refuse a mapping that is both. Code is copied in through the writable view, and the addresses
//!   given out are the executable view's. On AArch64, each data cache line of the new code is then
//!   cleaned and each instruction cache line invalidated, as the Arm architecture asks of a program
//!   that writes its own instructions (both steps are left out when `CTR_EL0` says that the caches
//!   need neither). x86-64 sees what was written with nothing to do, also through another address
//!   of the same memory, when the thread that wrote it runs it.
//! - **macOS on AArch64:** one `MAP_JIT` region, which a thread can either write or run.
//!   `pthread_jit_write_protect_np` lets the writing thread write it for the time of the copy,
//!   and `sys_icache_invalidate` makes the new code visible. A program signed with the hardened
//!   runtime needs the `com.apple.security.cs.allow-jit` entitlement for it.
//! - **Elsewhere,** [`CodeMemory::new`] fails with [`io::ErrorKind::Unsupported`], and the
//!   emulator runs its interpreter.
//!
//! # What is the caller's
//! This crate writes code, and runs none. **Running it is the caller's `unsafe`:** that the bytes
//! are a function for this host, and that no address is run after [`CodeMemory::reset`] gave its
//! place to other code, or after the memory was dropped. Code is written while nothing runs where
//! it is written; code before it may run at the same time, on any thread. **New code is visible to
//! the thread that wrote it.** On AArch64, another thread needs a context synchronisation event
//! of its own before it runs it (an `isb`, or a call to the system).

use std::io;

mod fastmem;
pub use fastmem::{
    AliasProt, ArenaAlias, FastmemArena, FastmemControl, FastmemGuard, FastmemRegion,
    FaultCallback, FaultInfo,
};

#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "twice.rs"]
mod os;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "macos.rs"]
mod os;

#[cfg(all(target_os = "windows", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "windows.rs"]
mod os;

#[cfg(not(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", any(target_arch = "x86_64", target_arch = "aarch64"))
)))]
#[path = "none.rs"]
mod os;

/// A region of memory for code, filled from its start.
pub struct CodeMemory {
    region: os::Region,
    /// How many bytes it has: what was asked for, rounded up to whole pages.
    len: usize,
    /// How many of them are used.
    used: usize,
}

// SAFETY: the region's mappings belong to this value alone and have no thread of their own. On
// macOS, the write protection is turned off and on again for the calling thread within each write.
unsafe impl Send for CodeMemory {}

impl CodeMemory {
    /// Reserves at least `len` bytes for code: whole pages, at least one.
    ///
    /// # Errors
    /// The host is not one of those above ([`io::ErrorKind::Unsupported`]), or the system gave no
    /// memory that can be run.
    pub fn new(len: usize) -> io::Result<Self> {
        let region = os::Region::new(len.max(1))?;
        let len = region.len();
        Ok(Self { region, len, used: 0 })
    }

    /// Copies `code` to the next free place ([`CodeMemory::next`]) and makes it visible to
    /// instruction fetch. Gives its address, from which it can be run, or `None` when it does not
    /// fit.
    pub fn push(&mut self, code: &[u8]) -> Option<*const u8> {
        let end = self.used.checked_add(code.len())?;
        if end > self.len {
            return None;
        }
        let at = self.next();
        // SAFETY: `used + code.len() <= len`, so the bytes are inside of the region. Nothing runs
        // there: what was given out before is below `used`, and after a reset nothing that was
        // given out may run (the crate's docs).
        unsafe { self.region.write(self.used, code) };
        self.used = end;
        Some(at)
    }

    /// The same, for code made of 32-bit words, as AArch64's instructions are. They are copied
    /// in the host's order of bytes, which is little-endian on every host here, as AArch64's
    /// instructions are in memory.
    pub fn push_words(&mut self, code: &[u32]) -> Option<*const u8> {
        // SAFETY: the words are initialised and have no padding, a byte needs no alignment, and the
        // bytes are the words' own, for as long as `code` is borrowed.
        let bytes = unsafe {
            std::slice::from_raw_parts(code.as_ptr().cast::<u8>(), std::mem::size_of_val(code))
        };
        self.push(bytes)
    }

    /// Writes `code` over code that is already in the region, at `at`: an address that
    /// [`CodeMemory::push`] gave out, or one inside such code. It is made visible to instruction
    /// fetch as pushed code is: a recompiler links a jump to code it placed later, and undoes the
    /// link when that code goes. `false`, and nothing written, when the bytes are not all inside
    /// what is used.
    ///
    /// # Safety
    /// Nothing may run the bytes while they are written, on any thread, and what they are after
    /// the write must be code that the caller may run where it runs them. On AArch64, another
    /// thread that runs them needs a context synchronisation event of its own first (the crate's
    /// docs).
    pub unsafe fn patch(&mut self, at: *const u8, code: &[u8]) -> bool {
        let start = self.region.run().cast_const() as usize;
        let Some(offset) = (at as usize).checked_sub(start) else { return false };
        if offset.checked_add(code.len()).is_none_or(|end| end > self.used) {
            return false;
        }
        // SAFETY: the bytes are inside of what is used, so of the region; that nothing runs them
        // meanwhile is the caller's.
        unsafe { self.region.write(offset, code) };
        true
    }

    /// The same, for code made of 32-bit words ([`CodeMemory::push_words`]).
    ///
    /// # Safety
    /// As [`CodeMemory::patch`].
    pub unsafe fn patch_words(&mut self, at: *const u8, code: &[u32]) -> bool {
        // SAFETY: as in `push_words`.
        let bytes = unsafe {
            std::slice::from_raw_parts(code.as_ptr().cast::<u8>(), std::mem::size_of_val(code))
        };
        // SAFETY: the caller's.
        unsafe { self.patch(at, bytes) }
    }

    /// Moves the next free place on to a multiple of `to` bytes (a power of two, up to a page),
    /// or to the end. The region starts at a page.
    ///
    /// # Panics
    /// If `to` is not a power of two.
    pub fn align(&mut self, to: usize) {
        assert!(to.is_power_of_two(), "an alignment of {to} bytes");
        self.used = self.used.next_multiple_of(to).min(self.len);
    }

    /// The address that the next [`CodeMemory::push`] puts its code at, for code that has to
    /// know where it will be.
    #[must_use]
    pub fn next(&self) -> *const u8 {
        self.region.run().wrapping_add(self.used).cast_const()
    }

    /// How many bytes are used.
    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// How many bytes it has.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.len
    }

    /// Forgets all code: the next push is at the start again. **No address that was given out
    /// before may run after this** (the crate's docs).
    pub fn reset(&mut self) {
        self.used = 0;
    }
}

#[cfg(test)]
mod tests;
