//! Discs in a `.zip`, which is never unpacked as a whole.
//!
//! What a zip packs can only be unpacked from its start. So each file is unpacked once when the
//! disc is opened, without being kept, and the unpacker is copied every [`BETWEEN`] bytes. A read
//! goes on from the copy before it. This also finds files that are damaged.
//!
//! What only looks at a disc's start ([`Disc::open_start`]) does not need that, and only unpacks what
//! it reads.

use crate::{Disc, MAX_GDROM_SECTORS, SECTOR, Source, subq};
use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How a zip says that a file is not packed, and that it is, in the way that there is here.
const AS_IT_IS: u16 = 0;
const DEFLATED: u16 = 8;

/// How far the copies of the unpacker are from each other, in unpacked bytes. Each has about
/// 43 KB.
const BETWEEN: u64 = 2 << 20;

/// What was unpacked last, which the next bytes can repeat.
const WINDOW: usize = 1 << 15;

/// No cue sheet is longer.
const LONGEST_SHEET: u64 = 1 << 20;

/// More than all files of a CD or GD-ROM disc have.
const LARGEST: u64 = MAX_GDROM_SECTORS as u64 * SECTOR as u64;

/// A file in a zip, as its directory says it, and where it starts once that was looked up.
#[derive(Clone)]
struct Entry {
    name: String,
    method: u16,
    start: u64,
    packed: u64,
    size: u64,
    crc: u32,
    /// Where the zip says that it is.
    listed: forge_zip::Entry,
}

impl Entry {
    /// The same, with where it starts in the zip.
    fn placed(&self, zip: &mut dyn Source) -> io::Result<Self> {
        let start = forge_zip::data_start(&mut &mut *zip, &self.listed).map_err(wrong)?;
        Ok(Self { start, ..self.clone() })
    }
}

/// The files in a zip, and the one that is a disc: a cue sheet, or else a CHD.
struct Zip {
    path: PathBuf,
    entries: Vec<Entry>,
    disc: Option<usize>,
}

fn ends_with(name: &str, end: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case(end))
}

fn wrong(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

impl Zip {
    fn open(path: &Path) -> io::Result<Self> {
        let mut file = BufReader::new(crate::opened::open_source(path)?);
        let listed = forge_zip::read_directory(&mut file).map_err(wrong)?;
        let entries: Vec<Entry> = (listed.into_iter())
            .map(|listed| Entry {
                name: listed.name().to_owned(),
                method: listed.method(),
                start: 0,
                packed: listed.compressed_size(),
                size: listed.size(),
                crc: listed.crc32(),
                listed,
            })
            .collect();
        let first = |end| {
            let these = entries.iter().enumerate().filter(|(_, entry)| ends_with(&entry.name, end));
            these.min_by(|(_, a), (_, b)| a.name.cmp(&b.name)).map(|(i, _)| i)
        };
        let disc = first("gdi")
            .or_else(|| first("cue"))
            .or_else(|| first("chd"))
            .or_else(|| first("cdi"))
            .or_else(|| first("iso"));
        Ok(Self { path: path.into(), entries, disc })
    }

    /// `whole` reads or unpacks all of a file once, and checks it. Without it, only what is asked
    /// for is read.
    fn source(&self, entry: &Entry, whole: bool) -> io::Result<Box<dyn Source>> {
        if entry.listed.is_encrypted() {
            return Err(wrong(format!("{} has a password", entry.name)));
        }
        let mut file = crate::opened::open_source(&self.path)?;
        let entry = &entry.placed(&mut file)?;
        match entry.method {
            AS_IT_IS => {
                let length = entry.packed;
                let mut stored = Stored { file, start: entry.start, length, place: 0 };
                if whole {
                    stored.check(entry)?;
                }
                Ok(Box::new(BufReader::new(stored)))
            }
            DEFLATED if whole => Ok(Box::new(Packed::new(file, entry)?)),
            DEFLATED => Ok(Box::new(Packed::at_start(file, entry)?)),
            _ => Err(wrong(format!("{} is packed in a way that is not known", entry.name))),
        }
    }
}

/// Whether there is a disc in this zip.
pub fn has_disc(path: &Path) -> bool {
    Zip::open(path).is_ok_and(|zip| zip.disc.is_some())
}

/// Find an optional `.sbi` entry alongside `disc` inside the zip archive.
fn find_sbi<'a>(zip: &'a Zip, disc: &Entry) -> Option<&'a Entry> {
    let folder = disc.name.rfind('/').map_or("", |at| &disc.name[..=at]);
    let stem = disc.name.rsplit_once('.').map_or(disc.name.as_str(), |(s, _)| s);
    let exact = format!("{stem}.sbi");
    if let Some(entry) = zip.entries.iter().find(|e| e.name.eq_ignore_ascii_case(&exact)) {
        return Some(entry);
    }
    let mut in_folder = zip.entries.iter().filter(|e| {
        let e_folder = e.name.rfind('/').map_or("", |at| &e.name[..=at]);
        e_folder == folder && ends_with(&e.name, "sbi")
    });
    let first = in_folder.next()?;
    in_folder.next().is_none().then_some(first)
}

/// With `whole`, the disc's files are checked. Without it, only its start is to be read.
pub fn read(path: &Path, whole: bool) -> Result<Disc, String> {
    let zip = Zip::open(path).map_err(|e| e.to_string())?;
    let disc_entry =
        &zip.entries[zip.disc.ok_or("there is no .gdi, .cue, .chd, .cdi or .iso in it")?];
    let mut disc = if ends_with(&disc_entry.name, "chd") {
        // Its index can be at its end, and a packed file has to be unpacked to get there
        let whole = whole || disc_entry.method != AS_IT_IS;
        Disc::from_chd(zip.source(disc_entry, whole).map_err(|e| e.to_string())?)?
    } else if ends_with(&disc_entry.name, "cdi") {
        // Its footer is at EOF, so a deflated .cdi has to be indexed through once
        let whole = whole || disc_entry.method != AS_IT_IS;
        Disc::from_cdi(zip.source(disc_entry, whole).map_err(|e| e.to_string())?)?
    } else if ends_with(&disc_entry.name, "iso") {
        Disc::from_iso(zip.source(disc_entry, whole).map_err(|e| e.to_string())?)?
    } else if ends_with(&disc_entry.name, "gdi") {
        let mut sheet = Vec::new();
        if disc_entry.size > LONGEST_SHEET {
            return Err("its .gdi sheet is too long".into());
        }
        zip.source(disc_entry, true)
            .and_then(|source| source.take(LONGEST_SHEET).read_to_end(&mut sheet))
            .map_err(|e| e.to_string())?;
        let folder = disc_entry.name.rfind('/').map_or("", |at| &disc_entry.name[..=at]);
        let mut left = LARGEST;
        Disc::from_gdi(&String::from_utf8_lossy(&sheet), |name| {
            let name = format!("{folder}{name}");
            let same = |entry: &&Entry| entry.name == name;
            let entry = zip.entries.iter().find(same).or_else(|| {
                zip.entries.iter().find(|entry| entry.name.eq_ignore_ascii_case(&name))
            });
            let entry = entry.ok_or(io::ErrorKind::NotFound)?;
            left = left.checked_sub(entry.size).ok_or_else(|| wrong("it is larger than a disc"))?;
            zip.source(entry, whole)
        })?
    } else {
        let mut sheet = Vec::new();
        if disc_entry.size > LONGEST_SHEET {
            return Err("its cue sheet is too long".into());
        }
        zip.source(disc_entry, true)
            .and_then(|source| source.take(LONGEST_SHEET).read_to_end(&mut sheet))
            .map_err(|e| e.to_string())?;
        // Its files are beside it, and their names can have other capital letters
        let folder = disc_entry.name.rfind('/').map_or("", |at| &disc_entry.name[..=at]);
        let mut left = LARGEST;
        Disc::from_cue(&String::from_utf8_lossy(&sheet), |name| {
            let name = format!("{folder}{name}");
            let same = |entry: &&Entry| entry.name == name;
            let entry = zip.entries.iter().find(same).or_else(|| {
                zip.entries.iter().find(|entry| entry.name.eq_ignore_ascii_case(&name))
            });
            let entry = entry.ok_or(io::ErrorKind::NotFound)?;
            left = left.checked_sub(entry.size).ok_or_else(|| wrong("it is larger than a disc"))?;
            zip.source(entry, whole)
        })?
    };

    if whole && let Some(sbi_entry) = find_sbi(&zip, disc_entry) {
        if sbi_entry.size > subq::MAX_SBI_BYTES {
            return Err("its .sbi file is too long".into());
        }
        let mut sbi_bytes = Vec::new();
        zip.source(sbi_entry, true)
            .and_then(|source| source.take(subq::MAX_SBI_BYTES + 1).read_to_end(&mut sbi_bytes))
            .map_err(|e| e.to_string())?;
        disc = disc.with_sbi_bytes(&sbi_bytes)?;
    }

    Ok(disc)
}

/// Where a seek goes to.
fn seek(to: SeekFrom, place: u64, size: u64) -> io::Result<u64> {
    let place = match to {
        SeekFrom::Start(place) => Some(place),
        SeekFrom::End(by) => size.checked_add_signed(by),
        SeekFrom::Current(by) => place.checked_add_signed(by),
    };
    place.ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

/// A file that is in the zip as it is.
struct Stored {
    file: Box<dyn Source>,
    start: u64,
    length: u64,
    place: u64,
}

impl Stored {
    /// Reads all of it once, checks it, and goes back to its start.
    fn check(&mut self, entry: &Entry) -> io::Result<()> {
        let mut crc = crc32fast::Hasher::new();
        let mut bytes = vec![0; 1 << 16];
        let mut length = 0;
        loop {
            let read = match self.read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            if read == 0 {
                break;
            }
            crc.update(&bytes[..read]);
            length += read as u64;
        }
        if length != entry.size || crc.finalize() != entry.crc {
            return Err(wrong(format!("{} is damaged", entry.name)));
        }
        self.seek(SeekFrom::Start(0))?;
        Ok(())
    }
}

impl Read for Stored {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = self.length.saturating_sub(self.place);
        let length = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.file.seek(SeekFrom::Start(self.start + self.place))?;
        let read = self.file.read(&mut bytes[..length])?;
        self.place += read as u64;
        Ok(read)
    }
}

impl Seek for Stored {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.place = seek(to, self.place, self.length)?;
        Ok(self.place)
    }
}

/// An unpacker somewhere in a file.
#[derive(Clone)]
struct Unpacker {
    state: Box<DecompressorOxide>,
    window: Box<[u8]>,
    /// How many bytes were unpacked, and how many packed ones were used for them.
    unpacked: u64,
    used: u64,
}

impl Unpacker {
    fn new() -> Self {
        let window = vec![0; WINDOW].into();
        Self { state: Box::default(), window, unpacked: 0, used: 0 }
    }

    /// Whether it still has this byte.
    fn has(&self, place: u64) -> bool {
        place < self.unpacked && self.unpacked - place <= WINDOW as u64
    }
}

/// A packed file.
struct Packed {
    file: Box<dyn Source>,
    start: u64,
    packed: u64,
    size: u64,
    /// The copies, in order. The first one is at the file's start.
    copies: Vec<Unpacker>,
    now: Unpacker,
    /// Packed bytes that were read from the zip, and which of them comes next.
    input: Box<[u8]>,
    read: std::ops::Range<usize>,
    place: u64,
}

impl Packed {
    /// Nothing is unpacked or checked yet.
    fn at_start(file: Box<dyn Source>, entry: &Entry) -> io::Result<Self> {
        let mut packed = Self {
            file,
            start: entry.start,
            packed: entry.packed,
            size: entry.size,
            copies: vec![Unpacker::new()],
            now: Unpacker::new(),
            input: vec![0; 1 << 16].into(),
            read: 0..0,
            place: 0,
        };
        packed.go_on_from(0)?;
        Ok(packed)
    }

    /// Unpacks all of the file once, and checks it.
    fn new(file: Box<dyn Source>, entry: &Entry) -> io::Result<Self> {
        let mut packed = Self::at_start(file, entry)?;
        let damaged = || wrong(format!("{} is damaged", entry.name));
        let mut crc = crc32fast::Hasher::new();
        let mut next = BETWEEN;
        loop {
            let from = packed.now.unpacked as usize % WINDOW;
            let (unpacked, end) = packed.step().map_err(|_| damaged())?;
            crc.update(&packed.now.window[from..from + unpacked]);
            // Not one byte more than the directory says is ever unpacked and kept
            if packed.now.unpacked > packed.size {
                return Err(damaged());
            }
            if end {
                break;
            }
            if packed.now.unpacked >= next {
                next = packed.now.unpacked + BETWEEN;
                packed.copies.push(packed.now.clone());
            }
        }
        if packed.now.unpacked != packed.size || crc.finalize() != entry.crc {
            return Err(damaged());
        }
        packed.go_on_from(0)?;
        Ok(packed)
    }

    /// Goes on from one of the copies.
    fn go_on_from(&mut self, copy: usize) -> io::Result<()> {
        self.now.clone_from(&self.copies[copy]);
        self.read = 0..0;
        self.file.seek(SeekFrom::Start(self.start + self.now.used))?;
        Ok(())
    }

    /// Unpacks some more bytes, up to the window's end. It gives how many, and whether that was
    /// the end.
    fn step(&mut self) -> io::Result<(usize, bool)> {
        let left = self.packed - self.now.used;
        if self.read.is_empty() && left > 0 {
            let length = self.input.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = self.file.read(&mut self.input[..length])?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.read = 0..read;
        }
        let input = &self.input[self.read.clone()];
        let flags = if input.len() as u64 == left { 0 } else { TINFL_FLAG_HAS_MORE_INPUT };
        let at = self.now.unpacked as usize % WINDOW;
        let (status, used, unpacked) =
            decompress(&mut self.now.state, input, &mut self.now.window, at, flags);
        self.read.start += used;
        self.now.used += used as u64;
        self.now.unpacked += unpacked as u64;
        match status {
            TINFLStatus::Done => Ok((unpacked, true)),
            TINFLStatus::NeedsMoreInput | TINFLStatus::HasMoreOutput if used + unpacked > 0 => {
                Ok((unpacked, false))
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

impl Read for Packed {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.place >= self.size || bytes.is_empty() {
            return Ok(0);
        }
        if !self.now.has(self.place) {
            // The last copy that is not after it, unless it is nearer from here
            let copy = self.copies.partition_point(|copy| copy.unpacked <= self.place) - 1;
            let here = self.now.unpacked;
            if here > self.place || here < self.copies[copy].unpacked {
                self.go_on_from(copy)?;
            }
            while !self.now.has(self.place) {
                let (_, end) = self.step()?;
                if end && !self.now.has(self.place) {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
        let at = self.place as usize % WINDOW;
        let ready = usize::try_from(self.now.unpacked - self.place).unwrap_or(WINDOW);
        let length = bytes.len().min(ready).min(WINDOW - at);
        bytes[..length].copy_from_slice(&self.now.window[at..at + length]);
        self.place += length as u64;
        Ok(length)
    }
}

impl Seek for Packed {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.place = seek(to, self.place, self.size)?;
        Ok(self.place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use zip::CompressionMethod;
    use zip::write::{SimpleFileOptions, ZipWriter};

    /// Bytes that can be packed a little, and are different in each place.
    fn made(length: usize, seed: u32) -> Vec<u8> {
        let mut random = seed | 1;
        let mut bytes = Vec::with_capacity(length);
        while bytes.len() < length {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            bytes.extend(random.to_le_bytes());
            bytes.extend([(random >> 20) as u8; 5]);
        }
        bytes.truncate(length);
        bytes
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("forge-disc-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn zip(&self, name: &str, files: &[(&str, &[u8], CompressionMethod)]) -> PathBuf {
            let path = self.0.join(name);
            let mut zip = ZipWriter::new(File::create(&path).unwrap());
            for (name, bytes, method) in files {
                let options = SimpleFileOptions::default().compression_method(*method);
                zip.start_file(*name, options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const PACKED: CompressionMethod = CompressionMethod::Deflated;
    const STORED: CompressionMethod = CompressionMethod::Stored;

    #[test]
    fn any_place_can_be_read_in_any_order() {
        let folder = Folder::new("places");
        let bytes = made(3 * BETWEEN as usize + 12_345, 7);
        // Without copies of the unpacker too
        for (method, whole) in [(PACKED, true), (PACKED, false), (STORED, true)] {
            let path = folder.zip("a.zip", &[("a.bin", &bytes, method)]);
            let zip = Zip::open(&path).unwrap();
            let mut source = zip.source(&zip.entries[0], whole).unwrap();
            let mut place = 1_u64;
            for n in 0..400_u64 {
                // Far away, and then on from there, and back by a little
                place = match n % 4 {
                    0 => place.wrapping_mul(6_364_136_223_846_793_005) + n,
                    1 | 2 => place + 2352,
                    _ => place.saturating_sub(40_000),
                } % bytes.len() as u64;
                let mut read = vec![0; 2352.min(bytes.len() - place as usize)];
                source.seek(SeekFrom::Start(place)).unwrap();
                source.read_exact(&mut read).unwrap();
                assert!(read == bytes[place as usize..][..read.len()], "{method:?} {place}");
            }
            assert_eq!(source.seek(SeekFrom::End(0)).unwrap(), bytes.len() as u64);
            assert_eq!(source.read(&mut [0]).unwrap(), 0);
            assert!(source.seek(SeekFrom::Current(i64::MIN)).is_err());
        }
    }

    #[test]
    fn a_read_just_before_what_is_kept_goes_back() {
        let folder = Folder::new("kept");
        let bytes = made(BETWEEN as usize * 2, 9);
        let path = folder.zip("a.zip", &[("a.bin", &bytes, PACKED)]);
        let zip = Zip::open(&path).unwrap();
        let mut file = File::open(&path).unwrap();
        let entry = zip.entries[0].placed(&mut file).unwrap();
        let mut packed = Packed::new(Box::new(file), &entry).unwrap();
        for middle in [100_000, BETWEEN, BETWEEN + 100_000] {
            for back in WINDOW as u64 - 2..WINDOW as u64 + 3 {
                let mut read = [0; 64];
                packed.seek(SeekFrom::Start(middle)).unwrap();
                packed.read_exact(&mut read).unwrap();
                let place = packed.now.unpacked - back;
                packed.seek(SeekFrom::Start(place)).unwrap();
                packed.read_exact(&mut read).unwrap();
                assert!(read == bytes[place as usize..][..64], "{middle} {back}");
            }
        }
    }

    #[test]
    fn a_disc_is_the_same_from_a_zip() {
        let folder = Folder::new("same");
        let (first, second) = (made(900 * SECTOR, 1), made(300 * SECTOR, 2));
        let sheet = "FILE \"One.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n\
                     FILE \"two.bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 00 00:00:00\n    \
                     INDEX 01 00:02:00\n";
        std::fs::write(folder.0.join("disc.cue"), sheet).unwrap();
        std::fs::write(folder.0.join("One.bin"), &first).unwrap();
        std::fs::write(folder.0.join("two.bin"), &second).unwrap();
        // In a folder, with another name in capital letters, and one file as it is
        let files: [(&str, &[u8], CompressionMethod); 4] = [
            ("read me.txt", b"no", PACKED),
            ("d/ONE.BIN", &first, PACKED),
            ("d/two.bin", &second, STORED),
            ("d/Disc.CUE", sheet.as_bytes(), PACKED),
        ];
        let path = folder.zip("disc.ZIP", &files);
        assert!(Disc::is_in_zip(&path));
        let mut zipped = Disc::open(&path).unwrap();
        let mut plain = Disc::open(&folder.0.join("disc.cue")).unwrap();
        assert_eq!(zipped.tracks(), plain.tracks());
        let (mut a, mut b) = ([0; SECTOR], [0; SECTOR]);
        for n in 0..plain.sectors() {
            let sector = n * 7 % plain.sectors();
            zipped.read(sector, &mut a).unwrap();
            plain.read(sector, &mut b).unwrap();
            assert!(a == b, "{sector}");
        }
    }

    #[test]
    fn a_discs_start_is_read_without_the_rest() {
        let folder = Folder::new("start");
        let sheet = b"FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 00:01:00\n";
        let bytes = made(2000 * SECTOR, 5);
        for method in [PACKED, CompressionMethod::Stored] {
            let path = folder.zip("a.zip", &[("a.cue", sheet, method), ("a.bin", &bytes, method)]);
            let mut whole = Disc::open(&path).unwrap();
            let mut start = Disc::open_start(&path).unwrap();
            assert_eq!(whole.tracks(), start.tracks());
            let (mut a, mut b) = ([0; SECTOR], [0; SECTOR]);
            // Going back, and far from the start, are right too
            for sector in (0..16).chain([3, 0, 1500, 2, 1999]) {
                whole.read(sector, &mut a).unwrap();
                start.read(sector, &mut b).unwrap();
                assert_eq!(a, b, "{sector}");
            }
        }

        // Damage near the end: the start is the same, and all of it is not opened
        for (name, method) in [("b.zip", PACKED), ("c.zip", CompressionMethod::Stored)] {
            let path = folder.zip(name, &[("a.cue", sheet, PACKED), ("a.bin", &bytes, method)]);
            let (start, packed) = {
                let zip = Zip::open(&path).unwrap();
                (zip.entries[1].start as usize, zip.entries[1].packed as usize)
            };
            let mut damaged = std::fs::read(&path).unwrap();
            damaged[start + packed * 9 / 10] ^= 1;
            std::fs::write(&path, damaged).unwrap();
            assert!(Disc::open(&path).err().is_some_and(|why| why.contains("damaged")), "{name}");
            let mut disc = Disc::open_start(&path).unwrap();
            let mut sector = [0; SECTOR];
            for n in 0..16 {
                disc.read(n as u32, &mut sector).unwrap();
                assert_eq!(sector[..], bytes[n * SECTOR..][..SECTOR], "{n}");
            }
        }
    }

    #[test]
    fn a_damaged_start_never_stops_the_reader() {
        let folder = Folder::new("damaged-start");
        let sheet = b"FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
        let bytes = made(100 * SECTOR, 7);
        let path = folder.zip("a.zip", &[("a.cue", sheet, PACKED), ("a.bin", &bytes, PACKED)]);
        let whole = std::fs::read(&path).unwrap();
        for n in 0..300 {
            let mut damaged = whole.clone();
            damaged[whole.len() * n / 300] ^= 1 << (n % 8);
            std::fs::write(&path, damaged).unwrap();
            if let Ok(mut disc) = Disc::open_start(&path) {
                let mut sector = [0; SECTOR];
                for at in 0..16.min(disc.sectors()) {
                    let _ = disc.read(at, &mut sector);
                }
            }
        }
    }

    #[test]
    fn what_is_not_a_disc_or_is_damaged_is_an_error() {
        let folder = Folder::new("damaged");
        let game = folder.zip("game.zip", &[("game.bin", b"a game", PACKED)]);
        assert!(!Disc::is_in_zip(&game));
        assert!(Disc::open(&game).is_err());
        assert!(!Disc::is_in_zip(&folder.0.join("none.zip")));

        let sheet = b"FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
        let alone = folder.zip("alone.zip", &[("a.cue", sheet, PACKED)]);
        assert!(Disc::is_in_zip(&alone));
        assert!(Disc::open(&alone).is_err());

        let bytes = made(200 * SECTOR, 3);
        let path = folder.zip("a.zip", &[("a.cue", sheet, PACKED), ("a.bin", &bytes, PACKED)]);
        let whole = std::fs::read(&path).unwrap();
        assert!(Disc::open(&path).is_ok());
        let (start, packed) = {
            let zip = Zip::open(&path).unwrap();
            (zip.entries[1].start as usize, zip.entries[1].packed as usize)
        };
        // Each of these is in the packed bytes, which the checksum covers
        for n in 0..60 {
            let mut damaged = whole.clone();
            damaged[start + packed * n / 60] ^= 1 << (n % 8);
            std::fs::write(&path, damaged).unwrap();
            assert!(Disc::open(&path).is_err(), "{n}");
        }
        // A directory that says that there is less or more than there is
        let directory = whole.windows(4).rposition(|four| four == b"PK\x01\x02").unwrap();
        let length = bytes.len() as u32;
        for size in [0, 1, length - 2352, length + 2352, u32::MAX - 1] {
            let mut damaged = whole.clone();
            damaged[directory + 24..][..4].copy_from_slice(&size.to_le_bytes());
            std::fs::write(&path, damaged).unwrap();
            assert!(Disc::open(&path).is_err(), "{size}");
        }
        for length in (0..whole.len()).step_by(whole.len() / 50) {
            std::fs::write(&path, &whole[..length]).unwrap();
            assert!(Disc::open(&path).is_err(), "{length}");
        }
    }

    #[test]
    fn a_zip_loads_an_sbi_inside_the_archive_or_as_a_sidecar() {
        let folder = Folder::new("zip-sbi");
        let sheet = b"FILE \"g.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n";
        let bytes = made(16 * SECTOR, 11);
        let mut sbi = Vec::from(&b"SBI\0"[..]);
        sbi.extend([0x00, 0x02, 0x07, 1]);
        sbi.extend([0x41, 0x01, 0x01, 0x00, 0x00, 0x07, 0x00, 0x00, 0x02, 0x07]);

        // Bundled .sbi inside the zip.
        let bundled = folder.zip(
            "bundled.zip",
            &[("g.cue", sheet, PACKED), ("g.bin", &bytes, PACKED), ("g.sbi", &sbi, PACKED)],
        );
        let mut disc = Disc::open(&bundled).unwrap();
        assert!(disc.has_subchannel());
        assert!(crate::subq_crc_valid(&disc.read_subq(6).unwrap()));
        assert!(!crate::subq_crc_valid(&disc.read_subq(7).unwrap()));

        // External .sbi sidecar beside the zip.
        let sidecar_zip =
            folder.zip("sidecar.zip", &[("g.cue", sheet, PACKED), ("g.bin", &bytes, PACKED)]);
        std::fs::write(folder.0.join("sidecar.sbi"), &sbi).unwrap();
        let mut disc2 = Disc::open(&sidecar_zip).unwrap();
        assert!(disc2.has_subchannel());
        assert!(crate::subq_crc_valid(&disc2.read_subq(6).unwrap()));
        assert!(!crate::subq_crc_valid(&disc2.read_subq(7).unwrap()));
    }

    #[test]
    fn a_dvd_iso_in_a_zip_is_detected_and_read() {
        let folder = Folder::new("dvd-iso");
        let iso = made(32 * crate::DVD_SECTOR, 19);
        let path = folder.zip("game.zip", &[("game.iso", &iso, PACKED)]);
        assert!(Disc::is_in_zip(&path));
        let mut disc = Disc::open(&path).unwrap();
        assert!(disc.is_dvd());
        assert_eq!(disc.sectors(), 32);
        let mut user = [0u8; crate::DVD_SECTOR];
        disc.read_user_sector(7, &mut user).unwrap();
        assert_eq!(&user[..], &iso[7 * crate::DVD_SECTOR..8 * crate::DVD_SECTOR]);
    }

    #[test]
    fn a_gdrom_gdi_and_redump_cue_in_a_zip_are_detected_and_read() {
        let folder = Folder::new("gdrom-zip");
        let t1 = made(4 * SECTOR, 21);
        let t2 = made(4 * SECTOR, 22);
        let t3 = made(6 * SECTOR, 23);

        let gdi = b"3\n1 0 4 2352 track01.bin 0\n2 4 0 2352 track02.raw 0\n3 45000 4 2352 track03.bin 0\n";
        let gdi_zip = folder.zip(
            "game_gdi.zip",
            &[
                ("disc.gdi", gdi, PACKED),
                ("TRACK01.BIN", &t1, PACKED),
                ("track02.raw", &t2, STORED),
                ("track03.bin", &t3, PACKED),
            ],
        );
        assert!(Disc::is_in_zip(&gdi_zip));
        let mut gdi_disc = Disc::open(&gdi_zip).unwrap();
        assert!(gdi_disc.is_gdrom());
        assert_eq!(gdi_disc.sessions().len(), 2);
        let mut sec = [0u8; SECTOR];
        gdi_disc.read(45_000, &mut sec).unwrap();
        assert_eq!(&sec[..], &t3[..SECTOR]);

        let redump_cue = b"REM SINGLE-DENSITY AREA\nFILE \"t1.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\nFILE \"t2.bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\nREM HIGH-DENSITY AREA\nFILE \"t3.bin\" BINARY\n  TRACK 03 MODE1/2352\n    INDEX 01 00:00:00\n";
        let cue_zip = folder.zip(
            "game_redump.zip",
            &[
                ("game.cue", redump_cue, PACKED),
                ("t1.bin", &t1, PACKED),
                ("t2.bin", &t2, PACKED),
                ("t3.bin", &t3, PACKED),
            ],
        );
        assert!(Disc::is_in_zip(&cue_zip));
        let mut cue_disc = Disc::open_start(&cue_zip).unwrap();
        assert!(cue_disc.is_gdrom());
        cue_disc.read(45_005, &mut sec).unwrap();
        assert_eq!(&sec[..], &t3[5 * SECTOR..6 * SECTOR]);
    }
}
