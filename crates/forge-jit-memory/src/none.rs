//! Every other host: there is no region, and the emulator runs its interpreter.

use std::io;

/// No region can be made.
pub(crate) enum Region {}

impl Region {
    /// Fails: this host is not one that the crate knows how to write code for.
    pub(crate) fn new(_len: usize) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this host has no memory for compiled code here",
        ))
    }

    /// Its size in bytes.
    pub(crate) const fn len(&self) -> usize {
        match *self {}
    }

    /// Where its code runs.
    pub(crate) const fn run(&self) -> *mut u8 {
        match *self {}
    }

    /// Copies code.
    ///
    /// # Safety
    /// None: there is no region.
    pub(crate) unsafe fn write(&mut self, _at: usize, _code: &[u8]) {
        match *self {}
    }
}
