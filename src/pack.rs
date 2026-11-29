//! A batch's pictures as one file: a plain tar with nothing in it but names
//! and bytes. No owner, time or path of the machine that made it.

use std::fmt::Write as _;
use std::io::{self, Write};

use sha2::{Digest, Sha256};

/// Writes files into a tar.
pub struct Pack<W> {
    out: W,
    hash: Sha256,
    bytes: u64,
}

impl<W: Write> Pack<W> {
    /// A tar written to `out`.
    pub fn new(out: W) -> Self {
        Self { out, hash: Sha256::new(), bytes: 0 }
    }

    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        self.hash.update(data);
        self.bytes += data.len() as u64;
        self.out.write_all(data)
    }

    /// Adds a file.
    ///
    /// # Errors
    /// The name is longer than a plain tar takes, or writing failed.
    pub fn add(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        if name.len() >= 100 || data.len() >= 1 << 30 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "name or file too long"));
        }
        let mut head = [0_u8; 512];
        head[..name.len()].copy_from_slice(name.as_bytes());
        let mut field =
            |at: usize, text: &str| head[at..at + text.len()].copy_from_slice(text.as_bytes());
        field(100, "0000644\0");
        field(108, "0000000\0");
        field(116, "0000000\0");
        field(124, &format!("{:011o}\0", data.len()));
        field(136, "00000000000\0");
        field(148, "        ");
        field(156, "0");
        field(257, "ustar\x0000");
        let sum: u32 = head.iter().map(|&b| u32::from(b)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        self.put(&head)?;
        self.put(data)?;
        self.put(&[0; 512][..(512 - data.len() % 512) % 512])
    }

    /// Ends the tar. Its SHA-256 and its size.
    ///
    /// # Errors
    /// Writing failed.
    pub fn finish(mut self) -> io::Result<(String, u64)> {
        self.put(&[0; 1024])?;
        self.out.flush()?;
        let mut hex = String::new();
        for byte in self.hash.finalize() {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok((hex, self.bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_files_make_the_same_tar_of_whole_blocks() {
        let make = || {
            let mut out = Vec::new();
            let mut pack = Pack::new(&mut out);
            pack.add("a/0.jpg", &[7; 700]).unwrap();
            pack.add("b/0.jpg", &[]).unwrap();
            let made = pack.finish().unwrap();
            (out, made)
        };
        let (out, (hash, bytes)) = make();
        assert_eq!((out.len() as u64, out.len() % 512), (bytes, 0));
        assert_eq!(hash.len(), 64);
        assert_eq!(make(), (out, (hash, bytes)));
    }

    #[cfg(unix)]
    #[test]
    fn tar_reads_back_what_was_packed() {
        let path = std::env::temp_dir().join(format!("forge-pack-{}.tar", std::process::id()));
        let mut pack = Pack::new(std::fs::File::create(&path).unwrap());
        pack.add("a/0.jpg", b"picture").unwrap();
        pack.finish().unwrap();
        let out = std::process::Command::new("tar").arg("-xOf").arg(&path).arg("a/0.jpg").output();
        assert_eq!(out.unwrap().stdout, b"picture");
        let _ = std::fs::remove_file(&path);
    }
}
