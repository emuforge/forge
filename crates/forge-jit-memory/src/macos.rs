//! macOS on AArch64: one `MAP_JIT` region, which each thread can either write or run.

use std::io;

unsafe extern "C" {
    /// `<libkern/OSCacheControl.h>`: makes `len` bytes at `start` visible to instruction fetch.
    fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
}

/// The region.
pub(crate) struct Region {
    at: *mut u8,
    len: usize,
}

impl Region {
    /// Maps `len` bytes, rounded up to whole pages.
    pub(crate) fn new(len: usize) -> io::Result<Self> {
        // SAFETY: only asks for a number.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page =
            usize::try_from(page).ok().filter(|page| page.is_power_of_two()).unwrap_or(16384);
        let len = len.checked_next_multiple_of(page).ok_or(io::ErrorKind::InvalidInput)?;
        // SAFETY: a new private mapping at an address that the system chooses. It is the same
        // memory as nothing else.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { at: at.cast(), len })
    }

    /// Its size in bytes.
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Where its code runs.
    pub(crate) const fn run(&self) -> *mut u8 {
        self.at
    }

    /// Copies `code` to `at` bytes from the start, and makes it visible to instruction fetch.
    ///
    /// # Safety
    /// `at + code.len()` is at most its size, and no code runs there.
    pub(crate) unsafe fn write(&mut self, at: usize, code: &[u8]) {
        // SAFETY: the bytes are inside of the region (as the caller says), which nothing else
        // writes, and `code` is another allocation. This thread may write the region between the
        // two calls to `pthread_jit_write_protect_np`, which change it for this thread only, and
        // runs no code there meanwhile.
        unsafe {
            let to = self.at.add(at);
            libc::pthread_jit_write_protect_np(0);
            std::ptr::copy_nonoverlapping(code.as_ptr(), to, code.len());
            libc::pthread_jit_write_protect_np(1);
            sys_icache_invalidate(to.cast(), code.len());
        }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: exactly the mapping that `new` made. Nothing may run in it any more (the crate's
        // docs).
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}
