//! Linux and Android: one memory object, mapped writable at one address and executable at
//! another.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// `MFD_EXEC` (Linux 6.3): the memory object may be mapped executable, also where the system
/// makes memory objects without it non-executable (`vm.memfd_noexec`). Older kernels refuse the
/// flag, and then the object is made without it.
const MFD_EXEC: libc::c_uint = 0x0010;

/// The two views of one memory object.
pub(crate) struct Region {
    /// The executable view: the addresses code runs at.
    run: *mut u8,
    /// The writable view of the same pages.
    write: *mut u8,
    len: usize,
}

impl Region {
    /// Makes a memory object of `len` bytes, rounded up to whole pages, and maps it twice.
    pub(crate) fn new(len: usize) -> io::Result<Self> {
        // SAFETY: only asks for a number.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = usize::try_from(page).ok().filter(|page| page.is_power_of_two()).unwrap_or(4096);
        let len = len.checked_next_multiple_of(page).ok_or(io::ErrorKind::InvalidInput)?;
        let size = libc::off_t::try_from(len).map_err(|_| io::ErrorKind::InvalidInput)?;
        let made = |flags| {
            // SAFETY: the name is a string that ends with NUL. The call makes a new memory object,
            // and gives its descriptor or -1.
            let fd = unsafe { libc::memfd_create(c"forge-jit-memory".as_ptr(), flags) };
            if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(fd) }
        };
        let fd = match made(libc::MFD_CLOEXEC | MFD_EXEC) {
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => made(libc::MFD_CLOEXEC)?,
            other => other?,
        };
        // SAFETY: the descriptor was just made, and nothing else has it. It is closed at the end
        // of this function, and the mappings keep the object.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: the descriptor is open.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let map = |protection| {
            // SAFETY: a new shared mapping of the whole object, at an address that the system
            // chooses. It is the same memory as the other view, and nothing else.
            let at = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    protection,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            };
            if at == libc::MAP_FAILED {
                Err(io::Error::last_os_error())
            } else {
                Ok(at.cast::<u8>())
            }
        };
        let write = map(libc::PROT_READ | libc::PROT_WRITE)?;
        let run = map(libc::PROT_READ | libc::PROT_EXEC).inspect_err(|_| {
            // SAFETY: exactly the mapping made just above, which nothing uses.
            unsafe { libc::munmap(write.cast(), len) };
        })?;
        Ok(Self { run, write, len })
    }

    /// Its size in bytes.
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Where its code runs.
    pub(crate) const fn run(&self) -> *mut u8 {
        self.run
    }

    /// Copies `code` to `at` bytes from the start, and makes it visible to instruction fetch.
    ///
    /// # Safety
    /// `at + code.len()` is at most its size, and no code runs there.
    pub(crate) unsafe fn write(&mut self, at: usize, code: &[u8]) {
        // SAFETY: the bytes are inside of the writable view (as the caller says), which nothing
        // else writes, and `code` is another allocation.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.write.add(at), code.len());
        }
        // SAFETY: both ranges are inside of their views, as above.
        unsafe { sync(self.write.add(at), self.run.add(at), code.len()) };
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: exactly the two mappings that `new` made. Nothing may run in them any more (the
        // crate's docs).
        unsafe {
            libc::munmap(self.run.cast(), self.len);
            libc::munmap(self.write.cast(), self.len);
        }
    }
}

/// x86-64: instruction fetch sees what this thread wrote, through any address of the same memory.
///
/// # Safety
/// Nothing to keep.
#[cfg(target_arch = "x86_64")]
unsafe fn sync(_write: *mut u8, _run: *mut u8, _len: usize) {}

/// AArch64: makes `len` bytes written at `write` visible to instruction fetch at `run`, the other
/// view of the same memory. Each data cache line is cleaned to the point of unification, then each
/// instruction cache line invalidated, with the barriers between. `CTR_EL0` gives the lines' sizes,
/// and says when either step is not needed (`IDC`, `DIC`).
///
/// # Safety
/// Both ranges are mapped.
#[cfg(target_arch = "aarch64")]
unsafe fn sync(write: *mut u8, run: *mut u8, len: usize) {
    use std::arch::asm;
    let ctr: u64;
    // SAFETY: Linux lets a program read CTR_EL0 (or traps the read and answers it).
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    // The sizes are given as log2 of their number of 4-byte words.
    let data_line = 4usize << ((ctr >> 16) & 0xF);
    let code_line = 4usize << (ctr & 0xF);
    let (write, run) = (write as usize, run as usize);
    if ctr & (1 << 28) == 0 {
        let mut at = write & !(data_line - 1);
        while at < write + len {
            // SAFETY: `at` is in the mapped range, rounded down to its line. Cleaning a line
            // changes no memory.
            unsafe { asm!("dc cvau, {}", in(reg) at, options(nostack, preserves_flags)) };
            at += data_line;
        }
    }
    // SAFETY: a barrier only.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    if ctr & (1 << 29) == 0 {
        let mut at = run & !(code_line - 1);
        while at < run + len {
            // SAFETY: `at` is in the mapped range, rounded down to its line. Invalidating
            // instruction cache lines changes no memory.
            unsafe { asm!("ic ivau, {}", in(reg) at, options(nostack, preserves_flags)) };
            at += code_line;
        }
        // SAFETY: a barrier only.
        unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier only.
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}
