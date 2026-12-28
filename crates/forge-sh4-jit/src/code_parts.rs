//! Ring-partitioned executable code heap on [`forge_jit_memory::CodeMemory`].
//!
//! Divides the W^X code buffer into 8 partitions of 2 MiB (16 MiB total).
//! Permanent ABI trampolines live at the start of partition 0. When a partition
//! fills, only the oldest partition is evicted so callers unlink incoming jumps
//! into that partition without flushing the entire code cache.

use std::io;
use std::ops::Range;

use forge_jit_memory::CodeMemory;

/// Maximum native bytes emitted for a single compiled SH-4 basic block.
pub const MAX_BLOCK_BYTES: usize = 32 * 1024;
/// Default number of ring partitions in the code cache (16 x 2 MiB = 32 MiB).
pub const DEFAULT_PART_COUNT: usize = 16;
/// Default size of each ring partition (2 MiB; 16 x 2 MiB = 32 MiB total).
pub const DEFAULT_PART_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Part {
    /// `(block_key, code_ptr)` pairs residing in this partition.
    blocks: Vec<(u64, *const u8)>,
    /// Guest block keys targeted by direct-linked branches emitted in this partition.
    targets: Vec<u64>,
}

/// Metadata for a ring partition just evicted to reclaim code space.
pub struct Dropped {
    code_range: Range<usize>,
    /// Blocks that lived in the evicted partition.
    pub blocks: Vec<(u64, *const u8)>,
    /// Deduplicated direct-branch target keys referenced from the evicted partition.
    pub targets: Vec<u64>,
}

impl Dropped {
    /// Returns `true` if host address `ptr` lies inside the evicted partition.
    #[inline]
    #[must_use]
    pub fn contains(&self, ptr: *const u8) -> bool {
        self.code_range.contains(&(ptr as usize))
    }
}

/// Ring-partitioned executable code cache backed by [`CodeMemory`].
pub struct CodeParts {
    /// Underlying W^X executable code region.
    pub memory: CodeMemory,
    kept: usize,
    part_len: usize,
    parts: Vec<Part>,
    now: usize,
    at: usize,
    around: bool,
}

impl CodeParts {
    /// Allocates `count` ring partitions of `part_len` bytes each.
    ///
    /// # Errors
    /// Returns an OS error if [`CodeMemory::new`] fails or is unsupported.
    pub fn new(count: usize, part_len: usize) -> io::Result<Self> {
        assert!(count >= 2, "CodeParts requires at least 2 partitions");
        assert!(
            part_len > MAX_BLOCK_BYTES && part_len.is_power_of_two(),
            "part_len must be a power of two > MAX_BLOCK_BYTES"
        );
        let memory = CodeMemory::new(count * part_len)?;
        let parts = std::iter::repeat_with(Part::default).take(count).collect();
        Ok(Self { memory, kept: 0, part_len, parts, now: 0, at: 0, around: false })
    }

    /// Freezes permanent trampolines pushed so far and begins ring allocation.
    pub fn begin(&mut self) {
        for part in &mut self.parts {
            part.blocks.clear();
            part.targets.clear();
        }
        self.memory.align(16);
        self.now = 0;
        self.kept = self.memory.used();
        self.at = self.kept;
        self.around = false;
    }

    /// Resets all ring partitions while keeping permanent trampolines intact.
    pub fn clear_blocks(&mut self) {
        for part in &mut self.parts {
            part.blocks.clear();
            part.targets.clear();
        }
        self.now = 0;
        self.at = self.kept;
        self.around = false;
    }

    /// Base host executable address of the underlying `CodeMemory`.
    #[inline]
    #[must_use]
    pub fn base(&self) -> *const u8 {
        self.memory.next().wrapping_sub(self.memory.used())
    }

    /// Ensures the active partition has at least [`MAX_BLOCK_BYTES`] remaining,
    /// returning `Some(Dropped)` if advancing evicts an existing partition.
    pub fn make_room(&mut self) -> Option<Dropped> {
        let part_end = (self.now + 1) * self.part_len;
        if self.at + MAX_BLOCK_BYTES <= part_end {
            return None;
        }
        self.now += 1;
        if self.now == self.parts.len() {
            self.now = 0;
            self.around = true;
        }
        self.at = if self.now == 0 { self.kept } else { self.now * self.part_len };
        if !self.around {
            return None;
        }

        let Part { blocks, mut targets } = std::mem::take(&mut self.parts[self.now]);
        targets.sort_unstable();
        targets.dedup();
        let start = self.base() as usize;
        let code_range = (start + self.at)..(start + (self.now + 1) * self.part_len);
        Some(Dropped { code_range, blocks, targets })
    }

    /// Copies a compiled block into the active ring partition at 16-byte alignment.
    pub fn push(&mut self, code: &[u8]) -> Option<*const u8> {
        let aligned = self.at.next_multiple_of(16);
        let end = aligned.checked_add(code.len())?;
        if end > (self.now + 1) * self.part_len {
            return None;
        }
        let target = self.base().wrapping_add(aligned);
        let used = self.memory.used();
        if end <= used {
            // SAFETY: No compiled code runs while emitting blocks, and all references to
            // prior blocks in this reclaimed region were unlinked before reuse.
            let ok = unsafe { self.memory.patch(target, code) };
            debug_assert!(ok);
        } else if aligned < used {
            let prefix = used - aligned;
            // SAFETY: No compiled code runs while emitting blocks, and `[aligned..used)` is
            // reclaimed space after `clear_blocks()`.
            let ok = unsafe { self.memory.patch(target, &code[..prefix]) };
            debug_assert!(ok);
            let pushed = self.memory.push(&code[prefix..])?;
            debug_assert_eq!(pushed, self.base().wrapping_add(used));
        } else {
            let gap = aligned - used;
            if gap > 0 {
                const ZEROS: [u8; 256] = [0u8; 256];
                let mut rem = gap;
                while rem > 0 {
                    let chunk = rem.min(ZEROS.len());
                    let _ = self.memory.push(&ZEROS[..chunk])?;
                    rem -= chunk;
                }
            }
            let pushed = self.memory.push(code)?;
            debug_assert_eq!(pushed, target);
        }
        self.at = end;
        Some(target)
    }

    /// Patches bytes inside an already-pushed block (for branch linking/unlinking).
    ///
    /// # Safety
    /// No thread may be executing the patched bytes, and `bytes` must be valid host code.
    pub unsafe fn patch(&mut self, at: *const u8, bytes: &[u8]) -> bool {
        // SAFETY: Upheld by caller contract.
        unsafe { self.memory.patch(at, bytes) }
    }

    /// Records a block and its outgoing direct-branch targets in the active partition.
    pub fn note(&mut self, key: u64, code: *const u8, targets: impl Iterator<Item = u64>) {
        let part = &mut self.parts[self.now];
        part.blocks.push((key, code));
        part.targets.extend(targets);
    }
}
