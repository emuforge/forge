//! Opcode decryption traits, configurable schemes, and Data East hardware presets.
//!
//! Data East's encrypted 6502 modules (DECO16, DECO 222, DECO C10707, DECO Cassette,
//! DEC8, BurgerTime, Liberate, Pocket Gal) monitor the 6502 `SYNC` pin and transform
//! only bytes fetched during an M1 opcode-fetch cycle, leaving operand fetches and data
//! reads untouched.
//!
//! This module provides:
//! - [`OpcodeDecryptor`], a trait for arbitrary address- and byte-dependent decryption
//!   (including lookup tables, banked tables, and closures via [`FnDecryptor`]).
//! - [`DecryptorConfig`], a plain-data, savestate-friendly configuration embedded in
//!   [`crate::Config`] covering identity, XOR, bit-permutation + XOR, and
//!   address-conditioned bit-permutation schemes, along with Data East presets.

use forge_state::{StateIo, Stateful};

/// Decrypts a raw byte fetched during a 6502 `SYNC` opcode-fetch cycle.
pub trait OpcodeDecryptor {
    /// Transforms the raw opcode byte `raw` fetched from `addr` into the architectural
    /// 6502 / DECO16 opcode executed by the core.
    fn decrypt(&self, addr: u16, raw: u8) -> u8;
}

impl<T: OpcodeDecryptor + ?Sized> OpcodeDecryptor for &T {
    #[inline(always)]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        (**self).decrypt(addr, raw)
    }
}

/// Applies an 8-bit permutation `map` followed by XOR with `xor_mask`.
///
/// Output bit `i` (0..=7) receives input bit `map[i] & 7`.
#[inline]
#[must_use]
pub const fn apply_bit_permutation(raw: u8, map: [u8; 8], xor_mask: u8) -> u8 {
    let mut out = 0u8;
    let mut i = 0usize;
    while i < 8 {
        let src = map[i] & 7;
        if (raw >> src) & 1 != 0 {
            out |= 1u8 << i;
        }
        i += 1;
    }
    out ^ xor_mask
}

/// Returns the inverse bit-permutation map for a bijective `map`.
///
/// If `map` maps output bit `i` from input bit `map[i]`, the returned map satisfies
/// `apply_bit_permutation(apply_bit_permutation(x, map, 0), invert_bit_map(map), 0) == x`.
#[must_use]
pub const fn invert_bit_map(map: [u8; 8]) -> [u8; 8] {
    let mut inv = [0u8; 8];
    let mut i = 0usize;
    while i < 8 {
        inv[(map[i] & 7) as usize] = i as u8;
        i += 1;
    }
    inv
}

/// Builds a bit-permutation map that swaps bits `bit_a` and `bit_b` (each masked to `0..=7`).
#[must_use]
pub const fn swap_pair_map(bit_a: u8, bit_b: u8) -> [u8; 8] {
    let mut map = [0u8, 1, 2, 3, 4, 5, 6, 7];
    let a = (bit_a & 7) as usize;
    let b = (bit_b & 7) as usize;
    map.swap(a, b);
    map
}

/// Built-in, savestate-friendly opcode decryption configuration stored in [`crate::Config`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecryptorConfig {
    /// No decryption: opcodes pass through unmodified.
    #[default]
    Identity,
    /// XOR every opcode fetched within `min_addr..=max_addr` with `mask`.
    Xor {
        /// XOR bitmask applied to raw opcode bytes.
        mask: u8,
        /// Inclusive start of the encrypted address range.
        min_addr: u16,
        /// Inclusive end of the encrypted address range.
        max_addr: u16,
    },
    /// Permute opcode bits according to `map` and XOR with `xor_mask` within
    /// `min_addr..=max_addr`.
    ///
    /// Output bit `i` takes input bit `map[i] & 7`.
    BitSwap {
        /// Source bit index (`0..=7`) for each output bit `0..=7`.
        map: [u8; 8],
        /// XOR mask applied after the bit permutation.
        xor_mask: u8,
        /// Inclusive start of the encrypted address range.
        min_addr: u16,
        /// Inclusive end of the encrypted address range.
        max_addr: u16,
    },
    /// Permute opcode bits and XOR with `xor_mask` whenever
    /// `(addr & addr_mask) == addr_match`.
    AddressBitSwap {
        /// Address lines tested before applying the permutation.
        addr_mask: u16,
        /// Required masked address value to enable decryption.
        addr_match: u16,
        /// Source bit index (`0..=7`) for each output bit `0..=7`.
        map: [u8; 8],
        /// XOR mask applied after the bit permutation.
        xor_mask: u8,
    },
}

impl DecryptorConfig {
    /// Unencrypted identity passthrough.
    #[must_use]
    pub const fn identity() -> Self {
        Self::Identity
    }

    /// XORs all fetched opcodes with `mask` across the full 64 KiB address space.
    #[must_use]
    pub const fn xor(mask: u8) -> Self {
        Self::Xor { mask, min_addr: 0x0000, max_addr: 0xFFFF }
    }

    /// XORs opcodes fetched within `min_addr..=max_addr` with `mask`.
    #[must_use]
    pub const fn xor_in_range(mask: u8, min_addr: u16, max_addr: u16) -> Self {
        Self::Xor { mask, min_addr, max_addr }
    }

    /// Swaps `bit_a` and `bit_b` on all opcode fetches across the full 64 KiB address space.
    #[must_use]
    pub const fn swap_bits(bit_a: u8, bit_b: u8) -> Self {
        Self::BitSwap {
            map: swap_pair_map(bit_a, bit_b),
            xor_mask: 0,
            min_addr: 0x0000,
            max_addr: 0xFFFF,
        }
    }

    /// Swaps `bit_a` and `bit_b` on opcode fetches within `min_addr..=max_addr`.
    #[must_use]
    pub const fn swap_bits_in_range(bit_a: u8, bit_b: u8, min_addr: u16, max_addr: u16) -> Self {
        Self::BitSwap { map: swap_pair_map(bit_a, bit_b), xor_mask: 0, min_addr, max_addr }
    }

    /// Arbitrary bit permutation and XOR mask within `min_addr..=max_addr`.
    #[must_use]
    pub const fn bit_swap_xor(map: [u8; 8], xor_mask: u8, min_addr: u16, max_addr: u16) -> Self {
        Self::BitSwap { map, xor_mask, min_addr, max_addr }
    }

    /// Address-conditioned bit permutation and XOR mask, active whenever
    /// `(addr & addr_mask) == addr_match`.
    #[must_use]
    pub const fn address_bit_swap(
        addr_mask: u16,
        addr_match: u16,
        map: [u8; 8],
        xor_mask: u8,
    ) -> Self {
        Self::AddressBitSwap { addr_mask, addr_match, map, xor_mask }
    }

    /// Preset for Data East DECO 222 / BurgerTime style opcode bit-5/bit-6 swapping across
    /// the full address space.
    #[must_use]
    pub const fn deco222() -> Self {
        Self::swap_bits(5, 6)
    }

    /// Preset for DECO 222 style bit-5/bit-6 swapping limited to `min_addr..=max_addr`
    /// (for example ROM space `$C000..=$FFFF`, leaving RAM code unencrypted).
    #[must_use]
    pub const fn deco222_range(min_addr: u16, max_addr: u16) -> Self {
        Self::swap_bits_in_range(5, 6, min_addr, max_addr)
    }

    /// Preset for Data East DECO C10707 / Liberate / DEC8 style bit-5/bit-6 permutation
    /// with an optional post-swap `xor_mask`.
    #[must_use]
    pub const fn deco_c10707(xor_mask: u8) -> Self {
        Self::BitSwap { map: swap_pair_map(5, 6), xor_mask, min_addr: 0x0000, max_addr: 0xFFFF }
    }

    /// Preset for Data East DECO C10707 style bit-5/bit-6 permutation and `xor_mask`
    /// active within `min_addr..=max_addr`.
    #[must_use]
    pub const fn deco_c10707_range(xor_mask: u8, min_addr: u16, max_addr: u16) -> Self {
        Self::BitSwap { map: swap_pair_map(5, 6), xor_mask, min_addr, max_addr }
    }

    /// Preset for Data East Pocket Gal / DEC8 dual-pair bit permutation (swapping bits 5/6
    /// and bits 4/7) with an optional `xor_mask`.
    #[must_use]
    pub const fn deco_pocket_gal(xor_mask: u8) -> Self {
        Self::BitSwap {
            map: [0, 1, 2, 3, 7, 6, 5, 4],
            xor_mask,
            min_addr: 0x0000,
            max_addr: 0xFFFF,
        }
    }

    /// Preset for Pocket Gal / DEC8 dual-pair bit permutation within `min_addr..=max_addr`.
    #[must_use]
    pub const fn deco_pocket_gal_range(xor_mask: u8, min_addr: u16, max_addr: u16) -> Self {
        Self::BitSwap { map: [0, 1, 2, 3, 7, 6, 5, 4], xor_mask, min_addr, max_addr }
    }

    /// Compiles this decryptor's byte transform at a representative `sample_addr` into a
    /// 256-byte lookup table.
    #[must_use]
    pub fn to_table(&self, sample_addr: u16) -> [u8; 256] {
        let mut table = [0u8; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = self.decrypt(sample_addr, i as u8);
        }
        table
    }
}

impl OpcodeDecryptor for DecryptorConfig {
    #[inline]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        match *self {
            Self::Identity => raw,
            Self::Xor { mask, min_addr, max_addr } => {
                if addr >= min_addr && addr <= max_addr {
                    raw ^ mask
                } else {
                    raw
                }
            }
            Self::BitSwap { map, xor_mask, min_addr, max_addr } => {
                if addr >= min_addr && addr <= max_addr {
                    apply_bit_permutation(raw, map, xor_mask)
                } else {
                    raw
                }
            }
            Self::AddressBitSwap { addr_mask, addr_match, map, xor_mask } => {
                if (addr & addr_mask) == addr_match {
                    apply_bit_permutation(raw, map, xor_mask)
                } else {
                    raw
                }
            }
        }
    }
}

impl Stateful for DecryptorConfig {
    fn state(&mut self, io: &mut StateIo) {
        let mut kind = match self {
            Self::Identity => 0u8,
            Self::Xor { .. } => 1,
            Self::BitSwap { .. } => 2,
            Self::AddressBitSwap { .. } => 3,
        };
        kind.state(io);
        let (mut p0, mut p1, mut mask, mut map) = match *self {
            Self::Identity => (0u16, 0u16, 0u8, [0u8; 8]),
            Self::Xor { mask, min_addr, max_addr } => (min_addr, max_addr, mask, [0u8; 8]),
            Self::BitSwap { map, xor_mask, min_addr, max_addr } => {
                (min_addr, max_addr, xor_mask, map)
            }
            Self::AddressBitSwap { addr_mask, addr_match, map, xor_mask } => {
                (addr_mask, addr_match, xor_mask, map)
            }
        };
        p0.state(io);
        p1.state(io);
        mask.state(io);
        map.state(io);
        if io.loading() {
            for slot in &mut map {
                *slot &= 7;
            }
            *self = match kind {
                0 => Self::Identity,
                1 => Self::Xor { mask, min_addr: p0, max_addr: p1 },
                2 => Self::BitSwap { map, xor_mask: mask, min_addr: p0, max_addr: p1 },
                3 => Self::AddressBitSwap { addr_mask: p0, addr_match: p1, map, xor_mask: mask },
                _ => {
                    io.fail("unknown DECO16 decryptor configuration tag");
                    *self
                }
            };
        }
    }
}

/// Passthrough decryptor that returns every fetched opcode unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdentityDecryptor;

impl OpcodeDecryptor for IdentityDecryptor {
    #[inline(always)]
    fn decrypt(&self, _addr: u16, raw: u8) -> u8 {
        raw
    }
}

/// XOR decryptor active across an inclusive address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XorDecryptor {
    /// XOR mask applied to opcode bytes.
    pub mask: u8,
    /// Inclusive start address.
    pub min_addr: u16,
    /// Inclusive end address.
    pub max_addr: u16,
}

impl XorDecryptor {
    /// Creates an XOR decryptor active across `$0000..=$FFFF`.
    #[must_use]
    pub const fn new(mask: u8) -> Self {
        Self { mask, min_addr: 0x0000, max_addr: 0xFFFF }
    }

    /// Creates an XOR decryptor active only within `min_addr..=max_addr`.
    #[must_use]
    pub const fn with_range(mask: u8, min_addr: u16, max_addr: u16) -> Self {
        Self { mask, min_addr, max_addr }
    }
}

impl OpcodeDecryptor for XorDecryptor {
    #[inline]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        if addr >= self.min_addr && addr <= self.max_addr { raw ^ self.mask } else { raw }
    }
}

/// Fast precomputed bit-permutation + XOR decryptor backed by a 256-byte lookup table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitPermutationDecryptor {
    table: [u8; 256],
    /// Inclusive start address.
    pub min_addr: u16,
    /// Inclusive end address.
    pub max_addr: u16,
}

impl BitPermutationDecryptor {
    /// Builds a decryptor from a bit map (`output[i] = input[map[i] & 7]`) and `xor_mask`,
    /// active across `$0000..=$FFFF`.
    #[must_use]
    pub const fn from_bit_map(map: [u8; 8], xor_mask: u8) -> Self {
        Self::from_bit_map_in_range(map, xor_mask, 0x0000, 0xFFFF)
    }

    /// Builds a decryptor from a bit map and `xor_mask`, active within `min_addr..=max_addr`.
    #[must_use]
    pub const fn from_bit_map_in_range(
        map: [u8; 8],
        xor_mask: u8,
        min_addr: u16,
        max_addr: u16,
    ) -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = apply_bit_permutation(i as u8, map, xor_mask);
            i += 1;
        }
        Self { table, min_addr, max_addr }
    }

    /// Builds a decryptor that swaps bits `bit_a` and `bit_b` across `$0000..=$FFFF`.
    #[must_use]
    pub const fn swap_bits(bit_a: u8, bit_b: u8) -> Self {
        Self::from_bit_map(swap_pair_map(bit_a, bit_b), 0)
    }

    /// Returns the precomputed 256-byte opcode lookup table.
    #[must_use]
    pub const fn table(&self) -> &[u8; 256] {
        &self.table
    }
}

impl OpcodeDecryptor for BitPermutationDecryptor {
    #[inline]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        if addr >= self.min_addr && addr <= self.max_addr {
            self.table[usize::from(raw)]
        } else {
            raw
        }
    }
}

/// Arbitrary 256-byte opcode substitution table decryptor.
///
/// Suitable for DECO Cassette System PROM/RAM opcode tables and custom board scramblers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDecryptor {
    /// Substitution table mapping raw opcode byte -> decrypted opcode byte.
    pub table: [u8; 256],
    /// Inclusive start address where decryption applies.
    pub min_addr: u16,
    /// Inclusive end address where decryption applies.
    pub max_addr: u16,
}

impl TableDecryptor {
    /// Creates a table decryptor active across `$0000..=$FFFF`.
    #[must_use]
    pub const fn new(table: [u8; 256]) -> Self {
        Self { table, min_addr: 0x0000, max_addr: 0xFFFF }
    }

    /// Creates a table decryptor active only within `min_addr..=max_addr`.
    #[must_use]
    pub const fn with_range(table: [u8; 256], min_addr: u16, max_addr: u16) -> Self {
        Self { table, min_addr, max_addr }
    }

    /// Builds a table decryptor by evaluating `f(raw)` for all 256 byte values.
    #[must_use]
    pub fn from_fn(mut f: impl FnMut(u8) -> u8) -> Self {
        let mut table = [0u8; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = f(i as u8);
        }
        Self::new(table)
    }

    /// Builds a DECO Cassette style identity-initialized table that can be patched by a
    /// board driver as cassette encryption keys are programmed.
    #[must_use]
    pub const fn identity() -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = i as u8;
            i += 1;
        }
        Self::new(table)
    }
}

impl OpcodeDecryptor for TableDecryptor {
    #[inline]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        if addr >= self.min_addr && addr <= self.max_addr {
            self.table[usize::from(raw)]
        } else {
            raw
        }
    }
}

/// Multi-table decryptor that selects among `N` 256-byte lookup tables using masked and
/// shifted address bits: `index = ((addr & addr_mask) >> addr_shift) as usize % N`.
///
/// Useful for Data East boards (such as DEC8, Liberate, or DECO Cassette variants) where
/// opcode decryption depends on address lines such as `A0`, `A1`, or upper ROM bank lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BankedTableDecryptor<const N: usize> {
    /// Lookup tables selected by the extracted address index.
    pub tables: [[u8; 256]; N],
    /// Bitmask applied to `addr` before shifting.
    pub addr_mask: u16,
    /// Right-shift count applied to `addr & addr_mask` to form the table index.
    pub addr_shift: u8,
    /// Inclusive start address where decryption applies.
    pub min_addr: u16,
    /// Inclusive end address where decryption applies.
    pub max_addr: u16,
}

impl<const N: usize> BankedTableDecryptor<N> {
    /// Creates a banked table decryptor active across `$0000..=$FFFF`.
    #[must_use]
    pub const fn new(tables: [[u8; 256]; N], addr_mask: u16, addr_shift: u8) -> Self {
        Self { tables, addr_mask, addr_shift, min_addr: 0x0000, max_addr: 0xFFFF }
    }

    /// Creates a banked table decryptor active only within `min_addr..=max_addr`.
    #[must_use]
    pub const fn with_range(
        tables: [[u8; 256]; N],
        addr_mask: u16,
        addr_shift: u8,
        min_addr: u16,
        max_addr: u16,
    ) -> Self {
        Self { tables, addr_mask, addr_shift, min_addr, max_addr }
    }
}

impl<const N: usize> OpcodeDecryptor for BankedTableDecryptor<N> {
    #[inline]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        if N == 0 || addr < self.min_addr || addr > self.max_addr {
            return raw;
        }
        let shift = u32::from(self.addr_shift & 15);
        let idx = usize::from((addr & self.addr_mask) >> shift) % N;
        self.tables[idx][usize::from(raw)]
    }
}

/// Closure adapter implementing [`OpcodeDecryptor`] for any `Fn(u16, u8) -> u8`.
#[derive(Clone, Copy, Debug)]
pub struct FnDecryptor<F: Fn(u16, u8) -> u8>(pub F);

impl<F: Fn(u16, u8) -> u8> OpcodeDecryptor for FnDecryptor<F> {
    #[inline(always)]
    fn decrypt(&self, addr: u16, raw: u8) -> u8 {
        (self.0)(addr, raw)
    }
}
