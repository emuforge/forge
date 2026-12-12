//! Windows (x86-64 and AArch64): one pagefile-backed memory object, mapped writable at one
//! address and executable at another (no page is writable and executable at once).

use std::ffi::c_void;
use std::io;
use std::ptr;

const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const FILE_MAP_WRITE: u32 = 0x0002;
const FILE_MAP_READ: u32 = 0x0004;
const FILE_MAP_EXECUTE: u32 = 0x0020;

#[repr(C)]
struct SystemInfo {
    oem_id: u32,
    page_size: u32,
    _rest: [usize; 6],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemInfo(info: *mut SystemInfo);
    fn CreateFileMappingW(
        hfile: *mut c_void,
        attrs: *const c_void,
        protect: u32,
        max_size_high: u32,
        max_size_low: u32,
        name: *const u16,
    ) -> *mut c_void;
    fn MapViewOfFile(
        mapping: *mut c_void,
        desired_access: u32,
        offset_high: u32,
        offset_low: u32,
        bytes_to_map: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn FlushInstructionCache(process: *mut c_void, base: *const c_void, size: usize) -> i32;
}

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
        let mut info = SystemInfo { oem_id: 0, page_size: 0, _rest: [0; 6] };
        // SAFETY: `info` is a valid writable SYSTEM_INFO buffer.
        unsafe { GetSystemInfo(&raw mut info) };
        let page =
            usize::try_from(info.page_size).ok().filter(|p| p.is_power_of_two()).unwrap_or(4096);
        let len = len.checked_next_multiple_of(page).ok_or(io::ErrorKind::InvalidInput)?;
        let size = len as u64;
        // SAFETY: anonymous pagefile-backed section with null attrs and null name.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_EXECUTE_READWRITE,
                (size >> 32) as u32,
                size as u32,
                ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `handle` is a valid section of `len` bytes.
        let write = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, len) };
        if write.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `handle` is valid and owned here.
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        // SAFETY: `handle` is a valid section of `len` bytes; mapped read+execute only.
        let run = unsafe { MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_EXECUTE, 0, 0, len) };
        // SAFETY: the mapped views keep the underlying section alive after closing the handle.
        unsafe { CloseHandle(handle) };
        if run.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `write` came from `MapViewOfFile` just above.
            unsafe { UnmapViewOfFile(write) };
            return Err(err);
        }
        Ok(Self { run: run.cast(), write: write.cast(), len })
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
        // else writes, and `code` is another allocation; `FlushInstructionCache` makes the range
        // in the executable view visible to instruction fetch on x86-64 and AArch64.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.write.add(at), code.len());
            FlushInstructionCache(GetCurrentProcess(), self.run.add(at).cast(), code.len());
        }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: exactly the two views that `new` mapped. Nothing may run in them any more (the
        // crate's docs).
        unsafe {
            UnmapViewOfFile(self.run.cast());
            UnmapViewOfFile(self.write.cast());
        }
    }
}
