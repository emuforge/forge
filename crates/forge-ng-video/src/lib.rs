//! SNK Neo Geo LSPC / LSPC2 video processor.
//!
//! # Sources
//!
//! - NeoGeo Development Wiki (`wiki.neogeodev.org`): "LSPC2", "Display timing",
//!   "Sprites", "Sprite shrinking", "Sprite graphics format", "Fix layer",
//!   "Fix graphics format", "Palettes", "L0 ROM", and "Memory mapped registers".
//!
//! # Display geometry & timing
//!
//! - Pixel clock: 6 MHz (`24 MHz / 4`), 384 pixels (768 68000 cycles) per scanline.
//! - 264 scanlines per NTSC frame:
//!   - Scanlines `0..8` (hardware counter `$0F8..=$0FF`): VSync
//!   - Scanlines `8..24` (hardware counter `$100..=$10F`): Top border (16 lines)
//!   - Scanlines `24..248` (hardware counter `$110..=$1EF`): Active display (224 lines)
//!   - Scanlines `248..264` (hardware counter `$1F0..=$1FF`): Bottom border (16 lines)
//! - Active framebuffer output: `320 × 224` RGBA8888 (the full 40×28 visible fix
//!   columns / 320 sprite pixels; most CRT games keep critical HUD inside the
//!   center 304×224 safe area).

#![forbid(unsafe_code)]

pub mod palette;
pub mod shrink;
mod state;

use palette::build_color_lut;
use shrink::{H_SHRINK_COLS, generate_l0_table};

/// Output framebuffer width in pixels (40 fix columns × 8 px).
pub const SCREEN_WIDTH: usize = 320;
/// Output framebuffer height in pixels (28 visible fix rows × 8 px).
pub const SCREEN_HEIGHT: usize = 224;
/// Total scanlines per NTSC frame.
pub const SCANLINES_PER_FRAME: u16 = 264;
/// First active visible scanline index (`0..264` space; hardware `$110`).
pub const FIRST_VISIBLE_SCANLINE: u16 = 24;
/// Exclusive end of active visible scanlines (`0..264` space; hardware `$1F0`).
pub const LAST_VISIBLE_SCANLINE: u16 = FIRST_VISIBLE_SCANLINE + SCREEN_HEIGHT as u16;
/// Hardware 9-bit raster counter base at scanline 0 (`$0F8`).
pub const RASTER_COUNTER_BASE: u16 = 0x0F8;
/// Maximum sprites evaluated per scanline by LSPC2 hardware.
pub const MAX_SPRITES_PER_LINE: usize = 96;
/// Total sprite slots in VRAM (`0..381`, with sprite 0 normally unused/sticky anchor).
pub const MAX_SPRITES: usize = 381;

/// Compact pre-decoded sprite header for one `height > 0` sprite slot.
#[derive(Clone, Copy)]
struct SpriteHeader {
    index: u16,
    y_pos: u16,
    sx: i16,
    v_shrink: u8,
    h_shrink: u8,
    height: u8,
    x_visible: bool,
}

/// Pre-resolved visible sprite entry for a single scanline.
#[derive(Debug, Clone, Copy, Default)]
struct LineSprite {
    scb1_off: u16,
    sx: i16,
    tile_row: u8,
    h_shrink: u8,
}

/// 256-entry lookup table spreading an 8-bit bitplane byte into bits `0, 4, 8, ..., 28`.
const BITPLANE_EXPAND: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut b = 0usize;
    while b < 256 {
        let mut out = 0u32;
        let mut bit = 0u32;
        while bit < 8 {
            if (b & (1 << bit)) != 0 {
                out |= 1u32 << (bit * 4);
            }
            bit += 1;
        }
        table[b] = out;
        b += 1;
    }
    table
};

/// Convert planar Neo Geo C-ROM tiles (128 bytes/tile: right half at `+0..64`,
/// left half at `+64..128`, 4 planar bytes `[bp0, bp1, bp2, bp3]` per 8-pixel row)
/// into packed 4bpp `u32` pairs (32 `u32` = 128 bytes/tile: `[left, right]` per row).
#[must_use]
pub fn pack_sprite_tiles(planar: &[u8]) -> Vec<u32> {
    let total_tiles = planar.len() / 128;
    let mut out = vec![0u32; total_tiles * 32];
    pack_sprite_tile_range(planar, &mut out, 0, total_tiles * 128);
    out
}

/// Update packed 4bpp sprite tile words in `packed` for every 128-byte tile
/// touched by planar byte range `[byte_start..byte_start + byte_len)`.
pub fn pack_sprite_tile_range(
    planar: &[u8],
    packed: &mut [u32],
    byte_start: usize,
    byte_len: usize,
) {
    if byte_len == 0 {
        return;
    }
    let max_tiles = (planar.len() / 128).min(packed.len() / 32);
    let first_tile = (byte_start / 128).min(max_tiles);
    let last_tile = byte_start.saturating_add(byte_len).div_ceil(128).min(max_tiles);
    for t in first_tile..last_tile {
        let src_base = t * 128;
        let dst_base = t * 32;
        for row in 0..16 {
            let lo = src_base + 64 + row * 4;
            let ro = src_base + row * 4;
            packed[dst_base + row * 2] = BITPLANE_EXPAND[usize::from(planar[lo])]
                | (BITPLANE_EXPAND[usize::from(planar[lo + 1])] << 1)
                | (BITPLANE_EXPAND[usize::from(planar[lo + 2])] << 2)
                | (BITPLANE_EXPAND[usize::from(planar[lo + 3])] << 3);
            packed[dst_base + row * 2 + 1] = BITPLANE_EXPAND[usize::from(planar[ro])]
                | (BITPLANE_EXPAND[usize::from(planar[ro + 1])] << 1)
                | (BITPLANE_EXPAND[usize::from(planar[ro + 2])] << 2)
                | (BITPLANE_EXPAND[usize::from(planar[ro + 3])] << 3);
        }
    }
}

/// Update a single packed 8-pixel half-row after a byte write at planar offset `byte_off`.
#[inline(always)]
pub fn pack_sprite_row_at(planar: &[u8], packed: &mut [u32], byte_off: usize) {
    let tile = byte_off >> 7;
    let in_tile = byte_off & 0x7F;
    let is_left = in_tile >= 64;
    let row = (in_tile & 63) >> 2;
    let dst_idx = tile * 32 + row * 2 + usize::from(!is_left);
    let base = byte_off & !3;
    if dst_idx < packed.len() && base + 3 < planar.len() {
        packed[dst_idx] = BITPLANE_EXPAND[usize::from(planar[base])]
            | (BITPLANE_EXPAND[usize::from(planar[base + 1])] << 1)
            | (BITPLANE_EXPAND[usize::from(planar[base + 2])] << 2)
            | (BITPLANE_EXPAND[usize::from(planar[base + 3])] << 3);
    }
}

/// Read-only source of 16×16 sprite tile rows (either planar bytes or pre-packed `u32` pairs).
trait SpriteTiles {
    fn total_tiles(&self) -> usize;
    fn row_packed(&self, tile_num: usize, row: usize) -> (u32, u32);
}

struct PlanarTiles<'a>(&'a [u8]);

impl SpriteTiles for PlanarTiles<'_> {
    #[inline(always)]
    fn total_tiles(&self) -> usize {
        self.0.len() / 128
    }

    #[inline(always)]
    fn row_packed(&self, tile_num: usize, row: usize) -> (u32, u32) {
        let tile_base = tile_num * 128;
        let left_off = tile_base + 64 + row * 4;
        let right_off = tile_base + row * 4;
        let lp0 = self.0[left_off];
        let lp1 = self.0[left_off + 1];
        let lp2 = self.0[left_off + 2];
        let lp3 = self.0[left_off + 3];
        let rp0 = self.0[right_off];
        let rp1 = self.0[right_off + 1];
        let rp2 = self.0[right_off + 2];
        let rp3 = self.0[right_off + 3];
        let left = if (lp0 | lp1 | lp2 | lp3) != 0 {
            BITPLANE_EXPAND[usize::from(lp0)]
                | (BITPLANE_EXPAND[usize::from(lp1)] << 1)
                | (BITPLANE_EXPAND[usize::from(lp2)] << 2)
                | (BITPLANE_EXPAND[usize::from(lp3)] << 3)
        } else {
            0
        };
        let right = if (rp0 | rp1 | rp2 | rp3) != 0 {
            BITPLANE_EXPAND[usize::from(rp0)]
                | (BITPLANE_EXPAND[usize::from(rp1)] << 1)
                | (BITPLANE_EXPAND[usize::from(rp2)] << 2)
                | (BITPLANE_EXPAND[usize::from(rp3)] << 3)
        } else {
            0
        };
        (left, right)
    }
}

struct PackedTiles<'a>(&'a [u32]);

impl SpriteTiles for PackedTiles<'_> {
    #[inline(always)]
    fn total_tiles(&self) -> usize {
        self.0.len() / 32
    }

    #[inline(always)]
    fn row_packed(&self, tile_num: usize, row: usize) -> (u32, u32) {
        let off = tile_num * 32 + row * 2;
        (self.0[off], self.0[off + 1])
    }
}

/// LSPC2 video processor state, VRAM, palette RAM, and framebuffer.
#[derive(Clone)]
pub struct Lspc2 {
    /// Lower 64 KiB VRAM (`$0000..=$7FFF`, 32,768 words): SCB1 (`$0000..$6FFF`),
    /// Fix map (`$7000..$74FF`), and spare area (`$7500..$7FFF`).
    pub vram_low: Box<[u16; 0x8000]>,
    /// Upper 4 KiB fast VRAM (`$8000..=$87FF`, 2,048 words): SCB2 (`$8000..$81FF`),
    /// SCB3 (`$8200..$83FF`), SCB4 (`$8400..$85FF`).
    pub vram_high: Box<[u16; 0x0800]>,
    /// Two 8 KiB palette banks (4,096 16-bit colors each: 256 palettes × 16 entries).
    pub palette_ram: Box<[[u16; 0x1000]; 2]>,
    /// VRAM address register (`$3C0000`).
    pub vram_addr: u16,
    /// VRAM auto-increment modulo (`$3C0004`, signed 16-bit).
    pub vram_mod: i16,
    /// Buffered word fetched from VRAM at `vram_addr` (`$3C0002` read).
    pub vram_read_buf: u16,
    /// Active palette bank (`0` or `1`, toggled via `$3A000F` / `$3A001F`).
    pub palette_bank: u8,
    /// Global shadow mode (`$3A0001` / `$3A0011`).
    pub shadow: bool,
    /// Auto-animation speed (frames per step minus 1, `REG_LSPCMODE` bits 15..8).
    pub auto_anim_speed: u8,
    /// Auto-animation disabled (`REG_LSPCMODE` bit 3).
    pub auto_anim_disable: bool,
    /// Current 3-bit auto-animation counter (`0..=7`).
    pub auto_anim_counter: u8,
    /// Frame countdown for auto-animation.
    pub auto_anim_frame: u8,
    /// 32-bit raster/pixel timer reload value (`$3C0008` high, `$3C000A` low).
    pub timer_reload: u32,
    /// 32-bit active raster/pixel timer countdown (clocked at 6 MHz pixel clock).
    pub timer_counter: u32,
    /// Timer control bits from `REG_LSPCMODE` bits 7..4:
    /// - bit 7 (`0x80`): reload timer when `REG_TIMERLOW` (`$3C000A`) is written
    /// - bit 6 (`0x40`): reload timer automatically when it hits 0
    /// - bit 5 (`0x20`): reload timer at start of first visible line (`$110`)
    /// - bit 4 (`0x10`): enable timer IRQ
    pub timer_control: u8,
    /// Pending raster timer IRQ (MVS/AES: IPL 2).
    pub timer_irq_pending: bool,
    /// Pending VBlank IRQ (MVS/AES: IPL 1; Neo Geo CD: IPL 2).
    pub vblank_irq_pending: bool,
    /// Current scanline within the 264-line frame (`0..264`).
    pub scanline: u16,
    /// Neo Geo CD video layer enables (always true on MVS/AES).
    pub fix_enabled: bool,
    /// Neo Geo CD sprite layer enable (always true on MVS/AES).
    pub sprites_enabled: bool,
    /// Neo Geo CD master video output enable (always true on MVS/AES).
    pub video_enabled: bool,
    /// True when system SFIX ROM is mapped instead of cartridge S-ROM (`$3A000A`/`$3A001A`).
    pub use_bios_fix: bool,
    /// Generated 64 KiB L0 vertical shrink table.
    l0_table: &'static [u8; 65536],
    /// Precomputed normal RGBA color lookup table.
    color_lut: &'static [[u8; 4]; 65536],
    /// Precomputed shadow RGBA color lookup table.
    shadow_lut: &'static [[u8; 4]; 65536],
    /// Cached normal RGBA colors for both palette banks (kept in sync with `palette_ram`).
    pal_rgba_normal: Box<[[[u8; 4]; 0x1000]; 2]>,
    /// Cached shadow RGBA colors for both palette banks (kept in sync with `palette_ram`).
    pal_rgba_shadow: Box<[[[u8; 4]; 0x1000]; 2]>,
    /// Cached `height > 0` sprite headers decoded from `vram_high` (SCB2/3/4).
    active_sprites: Vec<SpriteHeader>,
    /// True whenever `vram_high` changed and `active_sprites` must be rebuilt.
    scb_dirty: bool,
    /// Pre-bucketed visible sprites per scanline (built once at `y == 0` when SCB is static).
    line_sprites: Box<[LineSprite; SCREEN_HEIGHT * MAX_SPRITES_PER_LINE]>,
    /// Number of visible sprites cached in `line_sprites` for each scanline `0..224`.
    line_counts: Box<[u8; SCREEN_HEIGHT]>,
    /// True while `line_sprites` matches current `vram_high`.
    line_cache_valid: bool,
    /// Active per-scanline sprite evaluation cap (`MAX_SPRITES_PER_LINE = 96` on stock hardware).
    max_sprites_per_line: usize,
    /// Rendered `320 × 224` RGBA8888 framebuffer (`320 * 224 * 4` bytes).
    framebuffer: Box<[u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4]>,
}

impl Default for Lspc2 {
    fn default() -> Self {
        Self::new()
    }
}

impl Lspc2 {
    /// Create a newly powered-on LSPC2 video processor.
    #[must_use]
    pub fn new() -> Self {
        static L0: std::sync::OnceLock<Box<[u8; 65536]>> = std::sync::OnceLock::new();
        static COLOR: std::sync::OnceLock<Box<[[u8; 4]; 65536]>> = std::sync::OnceLock::new();
        static SHADOW: std::sync::OnceLock<Box<[[u8; 4]; 65536]>> = std::sync::OnceLock::new();
        let l0_table: &'static [u8; 65536] = L0.get_or_init(generate_l0_table);
        let color_lut: &'static [[u8; 4]; 65536] = COLOR.get_or_init(|| build_color_lut(false));
        let shadow_lut: &'static [[u8; 4]; 65536] = SHADOW.get_or_init(|| build_color_lut(true));
        let c0 = color_lut[0];
        let s0 = shadow_lut[0];
        Self {
            vram_low: vec![0u16; 0x8000].into_boxed_slice().try_into().expect("32K words"),
            vram_high: vec![0u16; 0x0800].into_boxed_slice().try_into().expect("2K words"),
            palette_ram: Box::new([[0u16; 0x1000]; 2]),
            vram_addr: 0,
            vram_mod: 1,
            vram_read_buf: 0,
            palette_bank: 0,
            shadow: false,
            auto_anim_speed: 0,
            auto_anim_disable: false,
            auto_anim_counter: 0,
            auto_anim_frame: 0,
            timer_reload: 0,
            timer_counter: 0,
            timer_control: 0,
            timer_irq_pending: false,
            vblank_irq_pending: false,
            scanline: 0,
            fix_enabled: true,
            sprites_enabled: true,
            video_enabled: true,
            use_bios_fix: true,
            l0_table,
            color_lut,
            shadow_lut,
            pal_rgba_normal: Box::new([[c0; 0x1000]; 2]),
            pal_rgba_shadow: Box::new([[s0; 0x1000]; 2]),
            active_sprites: Vec::with_capacity(MAX_SPRITES),
            scb_dirty: true,
            line_sprites: vec![LineSprite::default(); SCREEN_HEIGHT * MAX_SPRITES_PER_LINE]
                .into_boxed_slice()
                .try_into()
                .expect("line_sprites"),
            line_counts: Box::new([0u8; SCREEN_HEIGHT]),
            line_cache_valid: false,
            max_sprites_per_line: MAX_SPRITES_PER_LINE,
            framebuffer: vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4]
                .into_boxed_slice()
                .try_into()
                .expect("framebuffer"),
        }
    }

    /// Reset LSPC2 registers and IRQs (leaves VRAM/palette contents intact as on warm reset).
    pub fn reset(&mut self) {
        self.vram_addr = 0;
        self.vram_mod = 1;
        self.vram_read_buf = 0;
        self.palette_bank = 0;
        self.shadow = false;
        self.auto_anim_speed = 0;
        self.auto_anim_disable = false;
        self.auto_anim_counter = 0;
        self.auto_anim_frame = 0;
        self.timer_reload = 0;
        self.timer_counter = 0;
        self.timer_control = 0;
        self.timer_irq_pending = false;
        self.vblank_irq_pending = false;
        self.scanline = 0;
        self.fix_enabled = true;
        self.sprites_enabled = true;
        self.video_enabled = true;
        self.use_bios_fix = true;
        self.scb_dirty = true;
        self.line_cache_valid = false;
    }

    /// Return the rendered `320 × 224 × 4` RGBA8888 framebuffer.
    #[inline(always)]
    pub fn framebuffer(&self) -> &[u8] {
        self.framebuffer.as_slice()
    }

    /// Return the active per-scanline sprite evaluation limit (`96` on stock hardware).
    #[inline(always)]
    pub const fn max_sprites_per_line(&self) -> usize {
        self.max_sprites_per_line
    }

    /// Override the per-scanline sprite evaluation limit (clamped to `1..=MAX_SPRITES`).
    ///
    /// Stock hardware uses `MAX_SPRITES_PER_LINE` (`96`). Setting a higher limit
    /// (up to `MAX_SPRITES` = `381`) takes effect immediately on the next scanline
    /// without altering VRAM or savestate layout.
    pub fn set_max_sprites_per_line(&mut self, limit: usize) {
        let clamped = limit.clamp(1, MAX_SPRITES);
        if self.max_sprites_per_line != clamped {
            self.max_sprites_per_line = clamped;
            self.line_cache_valid = false;
        }
    }

    /// Read a word directly from VRAM (`0x0000..=0x7FFF` lower, `0x8000..=0x87FF` upper).
    #[inline(always)]
    pub fn read_vram(&self, addr: u16) -> u16 {
        if addr < 0x8000 {
            self.vram_low[usize::from(addr)]
        } else {
            self.vram_high[usize::from(addr & 0x07FF)]
        }
    }

    /// Write a word directly to VRAM (`0x0000..=0x7FFF` lower, `0x8000..=0x87FF` upper).
    #[inline(always)]
    pub fn write_vram(&mut self, addr: u16, val: u16) {
        if addr < 0x8000 {
            self.vram_low[usize::from(addr)] = val;
        } else {
            let idx = usize::from(addr & 0x07FF);
            if self.vram_high[idx] != val {
                self.vram_high[idx] = val;
                self.scb_dirty = true;
                self.line_cache_valid = false;
            }
        }
    }

    /// Read a word from the active palette RAM bank (`offset` in `0..4096`).
    #[inline(always)]
    pub fn read_palette(&self, index: usize) -> u16 {
        self.palette_ram[usize::from(self.palette_bank & 1)][index & 0x0FFF]
    }

    /// Write a word to the active palette RAM bank (`offset` in `0..4096`).
    #[inline(always)]
    pub fn write_palette(&mut self, index: usize, val: u16) {
        let bank = usize::from(self.palette_bank & 1);
        let idx = index & 0x0FFF;
        self.palette_ram[bank][idx] = val;
        let c = usize::from(val);
        self.pal_rgba_normal[bank][idx] = self.color_lut[c];
        self.pal_rgba_shadow[bank][idx] = self.shadow_lut[c];
    }

    /// Rebuild cached RGBA entries for one palette bank after direct bulk writes (e.g. CD DMA).
    pub fn rebuild_palette_cache_bank(&mut self, bank: usize) {
        let b = bank & 1;
        let raw = &self.palette_ram[b];
        let norm = &mut self.pal_rgba_normal[b];
        let shad = &mut self.pal_rgba_shadow[b];
        for i in 0..0x1000 {
            let c = usize::from(raw[i]);
            norm[i] = self.color_lut[c];
            shad[i] = self.shadow_lut[c];
        }
    }

    /// Rebuild cached RGBA entries for both palette banks (e.g. after savestate load).
    pub(crate) fn rebuild_caches(&mut self) {
        self.rebuild_palette_cache_bank(0);
        self.rebuild_palette_cache_bank(1);
        self.scb_dirty = true;
        self.line_cache_valid = false;
    }

    /// Populate `line_sprites`/`line_counts` for all 224 scanlines from `active_sprites`.
    fn build_line_sprite_cache(&mut self) {
        self.line_counts.fill(0);
        let mut line_seen = [0u8; SCREEN_HEIGHT];

        for spr in &self.active_sprites {
            if spr.v_shrink == 0xFF && spr.height < 33 {
                // Fast exact interval for unshrunk clipped sprites (the vast majority).
                let base = (16u16.wrapping_add(spr.y_pos)) & 0x1FF;
                let h_px = u16::from(spr.height) << 4;

                // Interval 1: no wrap around 512 (`sprite_line = base + y`).
                let end1 = usize::from(h_px.saturating_sub(base)).min(SCREEN_HEIGHT);
                for y in 0..end1 {
                    let seen = line_seen[y];
                    if seen < MAX_SPRITES_PER_LINE as u8 {
                        line_seen[y] = seen + 1;
                        if spr.x_visible {
                            let sl = usize::from(base) + y;
                            let c = usize::from(self.line_counts[y]);
                            self.line_sprites[y * MAX_SPRITES_PER_LINE + c] = LineSprite {
                                scb1_off: spr.index * 64 + ((sl >> 4) as u16) * 2,
                                sx: spr.sx,
                                tile_row: (sl & 0xF) as u8,
                                h_shrink: spr.h_shrink,
                            };
                            self.line_counts[y] = (c + 1) as u8;
                        }
                    }
                }

                // Interval 2: wrapped around 512 (`sprite_line = base + y - 512`).
                if base > 0 {
                    let start2 = usize::from(512 - base);
                    if start2 < SCREEN_HEIGHT {
                        let end2 = (start2 + usize::from(h_px)).min(SCREEN_HEIGHT);
                        for y in start2..end2 {
                            let seen = line_seen[y];
                            if seen < MAX_SPRITES_PER_LINE as u8 {
                                line_seen[y] = seen + 1;
                                if spr.x_visible {
                                    let sl = y - start2;
                                    let c = usize::from(self.line_counts[y]);
                                    self.line_sprites[y * MAX_SPRITES_PER_LINE + c] = LineSprite {
                                        scb1_off: spr.index * 64 + ((sl >> 4) as u16) * 2,
                                        sx: spr.sx,
                                        tile_row: (sl & 0xF) as u8,
                                        h_shrink: spr.h_shrink,
                                    };
                                    self.line_counts[y] = (c + 1) as u8;
                                }
                            }
                        }
                    }
                }
            } else {
                let v_base = usize::from(spr.v_shrink) * 256;
                for y in 0..SCREEN_HEIGHT {
                    let seen = line_seen[y];
                    if seen >= MAX_SPRITES_PER_LINE as u8 {
                        continue;
                    }
                    let y_in_256 = (y + 16) as u16;
                    let sprite_line = y_in_256.wrapping_add(spr.y_pos) & 0x1FF;
                    let (tile_slot, tile_row) = if spr.v_shrink == 0xFF {
                        (usize::from(sprite_line >> 4), usize::from(sprite_line & 0xF))
                    } else if spr.height >= 33 {
                        if sprite_line < 256 {
                            let b = self.l0_table[v_base + usize::from(sprite_line)];
                            (usize::from(b >> 4), usize::from(b & 0xF))
                        } else {
                            let inv = 511 - usize::from(sprite_line);
                            let b = self.l0_table[v_base + inv];
                            (usize::from((b >> 4) ^ 31), usize::from((b & 0xF) ^ 15))
                        }
                    } else {
                        let (slot, row) = if sprite_line < 256 {
                            if usize::from(sprite_line) > usize::from(spr.v_shrink) {
                                continue;
                            }
                            let b = self.l0_table[v_base + usize::from(sprite_line)];
                            (usize::from(b >> 4), usize::from(b & 0xF))
                        } else {
                            let inv = 511 - usize::from(sprite_line);
                            if inv > usize::from(spr.v_shrink) {
                                continue;
                            }
                            let b = self.l0_table[v_base + inv];
                            (usize::from((b >> 4) ^ 31), usize::from((b & 0xF) ^ 15))
                        };
                        if slot >= usize::from(spr.height) {
                            continue;
                        }
                        (slot, row)
                    };
                    line_seen[y] = seen + 1;
                    if spr.x_visible {
                        let c = usize::from(self.line_counts[y]);
                        self.line_sprites[y * MAX_SPRITES_PER_LINE + c] = LineSprite {
                            scb1_off: spr.index * 64 + (tile_slot as u16) * 2,
                            sx: spr.sx,
                            tile_row: tile_row as u8,
                            h_shrink: spr.h_shrink,
                        };
                        self.line_counts[y] = (c + 1) as u8;
                    }
                }
            }
        }
        self.line_cache_valid = true;
    }

    /// Rebuild `active_sprites` from SCB2/3/4 (`vram_high`) whenever `scb_dirty` is set.
    fn rebuild_active_sprites(&mut self) {
        self.active_sprites.clear();
        let mut prev_x: i32 = 0;
        let mut prev_y_pos: u16 = 0;
        let mut prev_v_shrink: u8 = 0xFF;
        let mut prev_h_shrink: u8 = 0x0F;
        let mut prev_height: u8 = 0;

        for s in 0..MAX_SPRITES {
            let scb2 = self.vram_high[s];
            let scb3 = self.vram_high[0x200 + s];
            let scb4 = self.vram_high[0x400 + s];

            let sticky = (scb3 & 0x0040) != 0;
            let h_shrink = ((scb2 >> 8) & 0x0F) as u8;
            let (x_pos, y_pos, v_shrink, height) = if sticky {
                let x = (prev_x + i32::from(prev_h_shrink) + 1) & 0x1FF;
                (x, prev_y_pos, prev_v_shrink, prev_height)
            } else {
                let x = i32::from((scb4 >> 7) & 0x1FF);
                let yp = (scb3 >> 7) & 0x1FF;
                let vs = (scb2 & 0xFF) as u8;
                let h = (scb3 & 0x3F) as u8;
                (x, yp, vs, h)
            };

            prev_x = x_pos;
            prev_y_pos = y_pos;
            prev_v_shrink = v_shrink;
            prev_h_shrink = h_shrink;
            prev_height = height;

            if height == 0 {
                continue;
            }

            let sx = if x_pos >= 0x1F0 { x_pos - 0x200 } else { x_pos };
            let width = i32::from(h_shrink) + 1;
            let x_visible = sx + width > 0 && sx < SCREEN_WIDTH as i32;
            self.active_sprites.push(SpriteHeader {
                index: s as u16,
                y_pos,
                sx: sx as i16,
                v_shrink,
                h_shrink,
                height,
                x_visible,
            });
        }
        self.scb_dirty = false;
    }

    /// Read an LSPC2 memory-mapped register (`$3C0000..=$3C000F`, masked by `addr & 0xE`).
    pub fn read_register(&self, addr: u32) -> u16 {
        match addr & 0xE {
            0x0 | 0x2 => self.vram_read_buf,
            0x4 => self.vram_mod as u16,
            0x6 => {
                // REG_LSPCMODE: bits 15..7 = 9-bit raster counter ($0F8..$1FF),
                // bit 3 = 0 (NTSC), bits 2..0 = auto-animation counter.
                let raster = RASTER_COUNTER_BASE + self.scanline;
                (raster << 7) | u16::from(self.auto_anim_counter & 7)
            }
            _ => 0xFFFF,
        }
    }

    /// Write an LSPC2 memory-mapped register (`$3C0000..=$3C000F`, masked by `addr & 0xE`).
    pub fn write_register(&mut self, addr: u32, val: u16) {
        match addr & 0xE {
            0x0 => {
                // REG_VRAMADDR: set address and prefetch read buffer.
                self.vram_addr = val;
                self.vram_read_buf = self.read_vram(self.vram_addr);
            }
            0x2 => {
                // REG_VRAMRW: write at current address, advance by modulo, refresh read buffer.
                self.write_vram(self.vram_addr, val);
                self.vram_addr = self.vram_addr.wrapping_add(self.vram_mod as u16);
                self.vram_read_buf = self.read_vram(self.vram_addr);
            }
            0x4 => {
                // REG_VRAMMOD
                self.vram_mod = val as i16;
            }
            0x6 => {
                // REG_LSPCMODE:
                // bits 15..8 = auto-anim speed
                // bits 7..4 = timer control (reload on write, reload on 0, reload on line, enable)
                // bit 3 = auto-anim disable
                self.auto_anim_speed = (val >> 8) as u8;
                self.timer_control = (val & 0xF0) as u8;
                self.auto_anim_disable = (val & 0x08) != 0;
            }
            0x8 => {
                // REG_TIMERHIGH
                self.timer_reload = (self.timer_reload & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            0xA => {
                // REG_TIMERLOW
                self.timer_reload = (self.timer_reload & 0xFFFF_0000) | u32::from(val);
                if self.timer_control & 0x80 != 0 {
                    self.timer_counter = self.timer_reload;
                }
            }
            0xC => {
                // REG_IRQACK:
                // bit 2 = acknowledge VBlank IRQ (IPL 1 on cart / IPL 2 on CD)
                // bit 1 = acknowledge Timer / HBlank IRQ (IPL 2 on cart)
                // bit 0 = acknowledge Cold Boot IRQ (handled by bus)
                if val & 0x04 != 0 {
                    self.vblank_irq_pending = false;
                }
                if val & 0x02 != 0 {
                    self.timer_irq_pending = false;
                }
            }
            0xE => {
                // REG_TIMERSTOP (PAL only; ignored in NTSC mode)
            }
            _ => unreachable!(),
        }
    }

    /// Advance the 6 MHz pixel timer by `pixels` cycles (384 pixels per scanline).
    /// Returns true if the timer IRQ became pending during this span.
    pub fn tick_timer(&mut self, pixels: u32) -> bool {
        if self.timer_control & 0x10 == 0 {
            return false;
        }
        if self.timer_counter == 0 {
            return false;
        }
        if pixels >= self.timer_counter {
            self.timer_irq_pending = true;
            if self.timer_control & 0x40 != 0 {
                // Auto-reload mode.
                let over = pixels - self.timer_counter;
                let period = self.timer_reload.saturating_add(1);
                if period > 0 {
                    self.timer_counter = period - (over % period);
                } else {
                    self.timer_counter = 0;
                }
            } else {
                self.timer_counter = 0;
            }
            true
        } else {
            self.timer_counter -= pixels;
            false
        }
    }

    /// Advance LSPC2 by one scanline, rendering it if visible, updating the
    /// raster timer reload, auto-animation counter, and VBlank IRQ.
    ///
    /// - `c_tiles`: decoded sprite ROM/RAM bytes (128 bytes per 16×16 tile,
    ///   quadrant order TR/BR/TL/BL, 4 planar bytes `[bp0, bp1, bp2, bp3]` per 8-pixel row).
    /// - `s_tiles`: active fix layer ROM/RAM bytes (32 bytes per 8×8 tile).
    pub fn step_scanline(&mut self, c_tiles: &[u8], s_tiles: &[u8]) {
        self.step_scanline_impl(PlanarTiles(c_tiles), s_tiles);
    }

    /// Advance LSPC2 by one scanline using pre-packed 4bpp sprite tiles from
    /// [`pack_sprite_tiles`] (32 `u32` = 128 bytes per 16×16 tile).
    pub fn step_scanline_packed(&mut self, c_tiles_packed: &[u32], s_tiles: &[u8]) {
        self.step_scanline_impl(PackedTiles(c_tiles_packed), s_tiles);
    }

    fn step_scanline_impl<T: SpriteTiles>(&mut self, c_tiles: T, s_tiles: &[u8]) {
        // Reload timer at start of active display if bit 5 is set.
        if self.scanline == FIRST_VISIBLE_SCANLINE && (self.timer_control & 0x20 != 0) {
            self.timer_counter = self.timer_reload;
        }

        if self.scanline >= FIRST_VISIBLE_SCANLINE && self.scanline < LAST_VISIBLE_SCANLINE {
            let y = usize::from(self.scanline - FIRST_VISIBLE_SCANLINE);
            self.render_scanline_impl(y, c_tiles, s_tiles);
        }

        // Advance timer across this scanline (384 pixel clocks at 6 MHz).
        self.tick_timer(384);

        self.scanline += 1;
        if self.scanline == LAST_VISIBLE_SCANLINE {
            // End of active display -> trigger VBlank IRQ.
            self.vblank_irq_pending = true;
            // Advance auto-animation counter once per frame.
            if self.auto_anim_frame == 0 {
                self.auto_anim_frame = self.auto_anim_speed;
                self.auto_anim_counter = self.auto_anim_counter.wrapping_add(1) & 7;
            } else {
                self.auto_anim_frame -= 1;
            }
        }
        if self.scanline >= SCANLINES_PER_FRAME {
            self.scanline = 0;
        }
    }

    /// Render a single active scanline `y` (`0..224`) into the RGBA framebuffer.
    pub fn render_scanline(&mut self, y: usize, c_tiles: &[u8], s_tiles: &[u8]) {
        self.render_scanline_impl(y, PlanarTiles(c_tiles), s_tiles);
    }

    fn render_scanline_impl<T: SpriteTiles>(&mut self, y: usize, c_tiles: T, s_tiles: &[u8]) {
        let total_tiles = c_tiles.total_tiles();
        let use_line_cache = self.max_sprites_per_line == MAX_SPRITES_PER_LINE;
        if self.sprites_enabled && total_tiles > 0 {
            if self.scb_dirty {
                self.rebuild_active_sprites();
            }
            if y == 0 && !self.line_cache_valid && use_line_cache {
                self.build_line_sprite_cache();
            }
        }

        let bank = usize::from(self.palette_bank & 1);
        let pal_rgba =
            if self.shadow { &self.pal_rgba_shadow[bank] } else { &self.pal_rgba_normal[bank] };
        let row_out = &mut self.framebuffer[y * SCREEN_WIDTH * 4..(y + 1) * SCREEN_WIDTH * 4];

        if !self.video_enabled {
            row_out.as_chunks_mut::<4>().0.fill([0, 0, 0, 0xFF]);
            return;
        }

        // Fill scanline with backdrop color at palette address $401FFE (word index 0x0FFF).
        let bg = pal_rgba[0x0FFF];
        row_out.as_chunks_mut::<4>().0.fill(bg);

        // 1. Sprite layer (up to 96 active sprites per scanline on stock hardware).
        if self.sprites_enabled && total_tiles > 0 {
            if self.line_cache_valid && use_line_cache {
                let count = usize::from(self.line_counts[y]);
                let base = y * MAX_SPRITES_PER_LINE;
                render_cached_sprites_on_line(
                    row_out,
                    &self.vram_low,
                    &self.line_sprites[base..base + count],
                    self.auto_anim_disable,
                    self.auto_anim_counter,
                    &c_tiles,
                    total_tiles,
                    pal_rgba,
                );
            } else {
                render_sprites_on_line(
                    y,
                    row_out,
                    &self.vram_low,
                    &self.active_sprites,
                    self.l0_table,
                    self.auto_anim_disable,
                    self.auto_anim_counter,
                    &c_tiles,
                    total_tiles,
                    pal_rgba,
                    self.max_sprites_per_line,
                );
            }
        }

        // 2. Fix layer (drawn on top of sprites; 40×28 visible tiles, rows 2..30 of 40×32 map).
        if self.fix_enabled && !s_tiles.is_empty() {
            render_fix_on_line(y, row_out, &self.vram_low, s_tiles, pal_rgba);
        }
    }
}

/// Blit one sprite scanline row from pre-packed 4bpp `(left_packed, right_packed)` words.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn draw_sprite_row<T: SpriteTiles>(
    row_px: &mut [[u8; 4]],
    vram_low: &[u16; 0x8000],
    scb1_off: usize,
    tile_row: usize,
    sx: i32,
    h_shrink: u8,
    auto_anim_disable: bool,
    auto_anim_counter: u8,
    c_tiles: &T,
    total_tiles: usize,
    pal_rgba: &[[u8; 4]; 0x1000],
) {
    let word0 = vram_low[scb1_off];
    let word1 = vram_low[scb1_off + 1];

    let mut tile_num = usize::from(word0) | (usize::from((word1 >> 4) & 0x0F) << 16);
    if !auto_anim_disable {
        if word1 & 0x0008 != 0 {
            tile_num = (tile_num & !7) | usize::from(auto_anim_counter & 7);
        } else if word1 & 0x0004 != 0 {
            tile_num = (tile_num & !3) | usize::from(auto_anim_counter & 3);
        }
    }
    if tile_num >= total_tiles {
        tile_num = if total_tiles.is_power_of_two() {
            tile_num & (total_tiles - 1)
        } else {
            tile_num % total_tiles
        };
    }

    let v_flip = (word1 & 0x0002) != 0;
    let row = if v_flip { 15 - tile_row } else { tile_row };
    let (left_packed, right_packed) = c_tiles.row_packed(tile_num, row);
    if (left_packed | right_packed) == 0 {
        return;
    }

    let palette_base = usize::from(word1 >> 8) * 16;
    let pal_slice: &[[u8; 4]; 16] = pal_rgba[palette_base..palette_base + 16].try_into().unwrap();
    let h_flip = (word1 & 0x0001) != 0;

    // Fast path for unshrunk full-width sprites fully inside the 320px scanline.
    if h_shrink == 15 && sx >= 0 && sx + 16 <= SCREEN_WIDTH as i32 {
        let dst: &mut [[u8; 4]; 16] =
            (&mut row_px[sx as usize..sx as usize + 16]).try_into().unwrap();
        if !h_flip {
            if left_packed != 0 {
                let opaque =
                    ((left_packed | (left_packed >> 1) | (left_packed >> 2) | (left_packed >> 3))
                        & 0x1111_1111)
                        == 0x1111_1111;
                if opaque {
                    dst[0] = pal_slice[(left_packed & 0xF) as usize];
                    dst[1] = pal_slice[((left_packed >> 4) & 0xF) as usize];
                    dst[2] = pal_slice[((left_packed >> 8) & 0xF) as usize];
                    dst[3] = pal_slice[((left_packed >> 12) & 0xF) as usize];
                    dst[4] = pal_slice[((left_packed >> 16) & 0xF) as usize];
                    dst[5] = pal_slice[((left_packed >> 20) & 0xF) as usize];
                    dst[6] = pal_slice[((left_packed >> 24) & 0xF) as usize];
                    dst[7] = pal_slice[(left_packed >> 28) as usize];
                } else {
                    let mut p = left_packed;
                    for px in &mut dst[0..8] {
                        let ci = (p & 0xF) as usize;
                        if ci != 0 {
                            *px = pal_slice[ci];
                        }
                        p >>= 4;
                    }
                }
            }
            if right_packed != 0 {
                let opaque = ((right_packed
                    | (right_packed >> 1)
                    | (right_packed >> 2)
                    | (right_packed >> 3))
                    & 0x1111_1111)
                    == 0x1111_1111;
                if opaque {
                    dst[8] = pal_slice[(right_packed & 0xF) as usize];
                    dst[9] = pal_slice[((right_packed >> 4) & 0xF) as usize];
                    dst[10] = pal_slice[((right_packed >> 8) & 0xF) as usize];
                    dst[11] = pal_slice[((right_packed >> 12) & 0xF) as usize];
                    dst[12] = pal_slice[((right_packed >> 16) & 0xF) as usize];
                    dst[13] = pal_slice[((right_packed >> 20) & 0xF) as usize];
                    dst[14] = pal_slice[((right_packed >> 24) & 0xF) as usize];
                    dst[15] = pal_slice[(right_packed >> 28) as usize];
                } else {
                    let mut p = right_packed;
                    for px in &mut dst[8..16] {
                        let ci = (p & 0xF) as usize;
                        if ci != 0 {
                            *px = pal_slice[ci];
                        }
                        p >>= 4;
                    }
                }
            }
        } else {
            if right_packed != 0 {
                let opaque = ((right_packed
                    | (right_packed >> 1)
                    | (right_packed >> 2)
                    | (right_packed >> 3))
                    & 0x1111_1111)
                    == 0x1111_1111;
                if opaque {
                    dst[7] = pal_slice[(right_packed & 0xF) as usize];
                    dst[6] = pal_slice[((right_packed >> 4) & 0xF) as usize];
                    dst[5] = pal_slice[((right_packed >> 8) & 0xF) as usize];
                    dst[4] = pal_slice[((right_packed >> 12) & 0xF) as usize];
                    dst[3] = pal_slice[((right_packed >> 16) & 0xF) as usize];
                    dst[2] = pal_slice[((right_packed >> 20) & 0xF) as usize];
                    dst[1] = pal_slice[((right_packed >> 24) & 0xF) as usize];
                    dst[0] = pal_slice[(right_packed >> 28) as usize];
                } else {
                    let mut p = right_packed;
                    for px in dst[0..8].iter_mut().rev() {
                        let ci = (p & 0xF) as usize;
                        if ci != 0 {
                            *px = pal_slice[ci];
                        }
                        p >>= 4;
                    }
                }
            }
            if left_packed != 0 {
                let opaque =
                    ((left_packed | (left_packed >> 1) | (left_packed >> 2) | (left_packed >> 3))
                        & 0x1111_1111)
                        == 0x1111_1111;
                if opaque {
                    dst[15] = pal_slice[(left_packed & 0xF) as usize];
                    dst[14] = pal_slice[((left_packed >> 4) & 0xF) as usize];
                    dst[13] = pal_slice[((left_packed >> 8) & 0xF) as usize];
                    dst[12] = pal_slice[((left_packed >> 12) & 0xF) as usize];
                    dst[11] = pal_slice[((left_packed >> 16) & 0xF) as usize];
                    dst[10] = pal_slice[((left_packed >> 20) & 0xF) as usize];
                    dst[9] = pal_slice[((left_packed >> 24) & 0xF) as usize];
                    dst[8] = pal_slice[(left_packed >> 28) as usize];
                } else {
                    let mut p = left_packed;
                    for px in dst[8..16].iter_mut().rev() {
                        let ci = (p & 0xF) as usize;
                        if ci != 0 {
                            *px = pal_slice[ci];
                        }
                        p >>= 4;
                    }
                }
            }
        }
        return;
    }

    let width = usize::from(h_shrink) + 1;
    let cols = &H_SHRINK_COLS[usize::from(h_shrink)];
    for (dx, &raw_col) in cols.iter().take(width).enumerate() {
        let px_x = sx + dx as i32;
        if px_x < 0 || px_x >= SCREEN_WIDTH as i32 {
            continue;
        }
        let col = if h_flip { 15 - usize::from(raw_col) } else { usize::from(raw_col) };
        let color_idx = if col < 8 {
            ((left_packed >> (col * 4)) & 0xF) as usize
        } else {
            ((right_packed >> ((col - 8) * 4)) & 0xF) as usize
        };
        if color_idx != 0 {
            row_px[px_x as usize] = pal_slice[color_idx];
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_cached_sprites_on_line<T: SpriteTiles>(
    row_out: &mut [u8],
    vram_low: &[u16; 0x8000],
    sprites: &[LineSprite],
    auto_anim_disable: bool,
    auto_anim_counter: u8,
    c_tiles: &T,
    total_tiles: usize,
    pal_rgba: &[[u8; 4]; 0x1000],
) {
    let row_px = row_out.as_chunks_mut::<4>().0;
    for spr in sprites {
        draw_sprite_row(
            row_px,
            vram_low,
            usize::from(spr.scb1_off),
            usize::from(spr.tile_row),
            i32::from(spr.sx),
            spr.h_shrink,
            auto_anim_disable,
            auto_anim_counter,
            c_tiles,
            total_tiles,
            pal_rgba,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_sprites_on_line<T: SpriteTiles>(
    y: usize,
    row_out: &mut [u8],
    vram_low: &[u16; 0x8000],
    active_sprites: &[SpriteHeader],
    l0_table: &[u8; 65536],
    auto_anim_disable: bool,
    auto_anim_counter: u8,
    c_tiles: &T,
    total_tiles: usize,
    pal_rgba: &[[u8; 4]; 0x1000],
    max_sprites_per_line: usize,
) {
    // Scanline in the 256-line coordinate space starting at $100: visible y=0 is line 16.
    let y_in_256 = (y + 16) as u16;

    let row_px = row_out.as_chunks_mut::<4>().0;
    let mut active_count: usize = 0;

    for spr in active_sprites {
        // Sprite-relative scanline (0..511): (y_in_256 + (496 - Y)) & 0x1FF.
        let sprite_line = y_in_256.wrapping_add(spr.y_pos) & 0x1FF;

        // Resolve tile index (0..31) and row within tile (0..15).
        // When `v_shrink == 0xFF` (no vertical shrinking, the common case), L0 is the
        // identity mapping across all 512 lines, avoiding the 64 KiB `l0_table` lookup.
        let (tile_slot, tile_row) = if spr.v_shrink == 0xFF {
            let slot = usize::from(sprite_line >> 4);
            if spr.height < 33 && slot >= usize::from(spr.height) {
                continue;
            }
            (slot, usize::from(sprite_line & 0xF))
        } else if spr.height >= 33 {
            // Full-height wrapping mode (512-line continuous sprite).
            if sprite_line < 256 {
                let b = l0_table[usize::from(spr.v_shrink) * 256 + usize::from(sprite_line)];
                (usize::from(b >> 4), usize::from(b & 0xF))
            } else {
                let inv = 511 - usize::from(sprite_line);
                let b = l0_table[usize::from(spr.v_shrink) * 256 + inv];
                (usize::from((b >> 4) ^ 31), usize::from((b & 0xF) ^ 15))
            }
        } else {
            // Clipped height mode (1..=32 tiles).
            let (slot, row) = if sprite_line < 256 {
                if usize::from(sprite_line) > usize::from(spr.v_shrink) {
                    continue;
                }
                let b = l0_table[usize::from(spr.v_shrink) * 256 + usize::from(sprite_line)];
                (usize::from(b >> 4), usize::from(b & 0xF))
            } else {
                let inv = 511 - usize::from(sprite_line);
                if inv > usize::from(spr.v_shrink) {
                    continue;
                }
                let b = l0_table[usize::from(spr.v_shrink) * 256 + inv];
                (usize::from((b >> 4) ^ 31), usize::from((b & 0xF) ^ 15))
            };
            if slot >= usize::from(spr.height) {
                continue;
            }
            (slot, row)
        };

        // Hardware limit: 96 active sprites per scanline (counted even if off-screen in X),
        // or the active override set via `Lspc2::set_max_sprites_per_line`.
        active_count += 1;
        if active_count > max_sprites_per_line {
            break;
        }

        if !spr.x_visible {
            continue;
        }

        let scb1_off = usize::from(spr.index) * 64 + tile_slot * 2;
        draw_sprite_row(
            row_px,
            vram_low,
            scb1_off,
            tile_row,
            i32::from(spr.sx),
            spr.h_shrink,
            auto_anim_disable,
            auto_anim_counter,
            c_tiles,
            total_tiles,
            pal_rgba,
        );
    }
}

fn render_fix_on_line(
    y: usize,
    row_out: &mut [u8],
    vram_low: &[u16; 0x8000],
    s_tiles: &[u8],
    pal_rgba: &[[u8; 4]; 0x1000],
) {
    let total_tiles = s_tiles.len() / 32;
    if total_tiles == 0 {
        return;
    }
    let row_px = row_out.as_chunks_mut::<4>().0;
    // Visible fix rows are rows 2..30 (top 2 rows = 16px top border).
    let tile_y = (y >> 3) + 2;
    let py = y & 7;

    let no_mod = total_tiles >= 4096;
    let pow2_mask = if total_tiles.is_power_of_two() { total_tiles - 1 } else { 0 };
    let (tile_spans, _) = row_px.as_chunks_mut::<8>();
    // Column-pair byte offsets in a 32-byte Neo Geo fix tile:
    // bytes 16..24 = cols 0..1, 24..32 = cols 2..3, 0..8 = cols 4..5, 8..16 = cols 6..7.
    for (tile_x, dst) in tile_spans.iter_mut().enumerate().take(40) {
        // Fix map at $7000 is stored column-major: 40 columns x 32 rows.
        let entry = vram_low[0x7000 + tile_x * 32 + tile_y];
        let mut tile_num = usize::from(entry & 0x0FFF);
        if !no_mod && tile_num >= total_tiles {
            tile_num = if pow2_mask != 0 { tile_num & pow2_mask } else { tile_num % total_tiles };
        }
        let tile = &s_tiles[tile_num * 32..tile_num * 32 + 32];
        let b0 = tile[py + 16];
        let b1 = tile[py + 24];
        let b2 = tile[py];
        let b3 = tile[py + 8];
        if (b0 | b1 | b2 | b3) == 0 {
            continue;
        }
        let palette_base = usize::from(entry >> 12) * 16;
        let pal_slice: &[[u8; 4]; 16] =
            pal_rgba[palette_base..palette_base + 16].try_into().unwrap();
        if b0 != 0 {
            let l0 = usize::from(b0 & 0x0F);
            let r0 = usize::from(b0 >> 4);
            if l0 != 0 {
                dst[0] = pal_slice[l0];
            }
            if r0 != 0 {
                dst[1] = pal_slice[r0];
            }
        }
        if b1 != 0 {
            let l1 = usize::from(b1 & 0x0F);
            let r1 = usize::from(b1 >> 4);
            if l1 != 0 {
                dst[2] = pal_slice[l1];
            }
            if r1 != 0 {
                dst[3] = pal_slice[r1];
            }
        }
        if b2 != 0 {
            let l2 = usize::from(b2 & 0x0F);
            let r2 = usize::from(b2 >> 4);
            if l2 != 0 {
                dst[4] = pal_slice[l2];
            }
            if r2 != 0 {
                dst[5] = pal_slice[r2];
            }
        }
        if b3 != 0 {
            let l3 = usize::from(b3 & 0x0F);
            let r3 = usize::from(b3 >> 4);
            if l3 != 0 {
                dst[6] = pal_slice[l3];
            }
            if r3 != 0 {
                dst[7] = pal_slice[r3];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    #[test]
    fn fix_layer_renders_column_major_tile_with_correct_palette_color() {
        let mut lspc = Lspc2::new();
        // Set palette 0 color 1 to pure red ($0F00 -> r5=30, dark=0 -> r6=61).
        lspc.write_palette(1, 0x0F00);
        // Backdrop = pure black with dark bit ($8000).
        lspc.write_palette(0x0FFF, 0x8000);
        // Place tile 1 with palette 0 at column 0, visible row 0 (VRAM row 2).
        lspc.write_vram(0x7000 + 2, 0x0001);

        // Build 2 fix tiles (64 bytes): tile 1 has pixel (0, 0) = color 1 (cols 0-1 -> offset 16).
        let mut s_tiles = vec![0u8; 64];
        s_tiles[32 + 16] = 0x01; // low nibble = col 0 = color 1

        lspc.render_scanline(0, &[], &s_tiles);
        let fb = lspc.framebuffer();
        // Pixel (0, 0) should be bright red; pixel (1, 0) should be black backdrop.
        assert!(fb[0] > 240 && fb[1] < 10 && fb[2] < 10 && fb[3] == 255);
        assert_eq!(&fb[4..8], &[0, 0, 0, 255]);
    }

    #[test]
    fn sprite_layer_renders_16x16_tile_at_scb3_496_origin() {
        let mut lspc = Lspc2::new();
        lspc.write_palette(16 + 3, 0x00F0); // Palette 1, color 3 = bright green
        lspc.write_palette(0x0FFF, 0x8000); // Backdrop black

        // Sprite 1 at (X=8, Y=0), full shrink ($0FFF), height = 1 tile.
        lspc.write_vram(0x8001, 0x0FFF); // SCB2
        lspc.write_vram(0x8201, (496u16 << 7) | 1); // SCB3: Y=0, height=1
        lspc.write_vram(0x8401, 8u16 << 7); // SCB4: X=8
        // SCB1 sprite 1 tile 0: tile #1, palette 1.
        lspc.write_vram(64, 1);
        lspc.write_vram(65, 1 << 8);

        // Build 2 sprite tiles (256 bytes): tile 1 row 0 left half col 0 = color 3 (bp0=1, bp1=1).
        let mut c_tiles = vec![0u8; 256];
        c_tiles[128 + 64] = 0x01; // bp0 bit 0
        c_tiles[128 + 65] = 0x01; // bp1 bit 0

        lspc.render_scanline(0, &c_tiles, &[]);
        let fb = lspc.framebuffer();
        // Pixel (8, 0) should be bright green.
        let off = 8 * 4;
        assert!(fb[off] < 10 && fb[off + 1] > 240 && fb[off + 2] < 10);
    }

    #[test]
    fn lspc2_state_roundtrip_preserves_vram_palette_and_registers() {
        let mut lspc = Lspc2::new();
        lspc.write_vram(0x1234, 0xBEEF);
        lspc.write_vram(0x8205, 0xCAFE);
        lspc.write_palette(42, 0x0F0F);
        lspc.vram_mod = 32;
        lspc.scanline = 120;
        lspc.timer_reload = 0x0001_2345;
        lspc.timer_counter = 0x0000_0400;

        let mut io = StateIo::save();
        lspc.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Lspc2::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored.read_vram(0x1234), 0xBEEF);
        assert_eq!(restored.read_vram(0x8205), 0xCAFE);
        assert_eq!(restored.read_palette(42), 0x0F0F);
        assert_eq!(restored.vram_mod, 32);
        assert_eq!(restored.scanline, 120);
        assert_eq!(restored.timer_counter, 0x0000_0400);
    }

    #[test]
    fn incremental_sprite_packing_matches_full_pack_sprite_tiles() {
        let mut planar = vec![0u8; 256];
        for (i, b) in planar.iter_mut().enumerate() {
            *b = ((i * 73 + 19) & 0xFF) as u8;
        }
        let full = pack_sprite_tiles(&planar);

        let mut ranged = vec![0u32; 64];
        pack_sprite_tile_range(&planar, &mut ranged, 10, 140);
        assert_eq!(ranged, full);

        // Mutate a single planar byte and verify pack_sprite_row_at matches full repack.
        planar[128 + 64 + 13] ^= 0xA5;
        pack_sprite_row_at(&planar, &mut ranged, 128 + 64 + 13);
        assert_eq!(ranged, pack_sprite_tiles(&planar));
    }

    #[test]
    fn sprite_line_limit_override_renders_past_96_and_restores_cleanly() {
        let mut lspc = Lspc2::new();
        lspc.write_palette(16 + 3, 0x00F0); // Palette 1, color 3 = bright green
        lspc.write_palette(0x0FFF, 0x8000); // Backdrop black

        // Place 96 dummy sprites on scanline 0 (off-screen X=360, still counted by LSPC2),
        // then sprite 97 visible at X=16.
        for s in 1..=96u16 {
            lspc.write_vram(0x8000 + s, 0x0FFF);
            lspc.write_vram(0x8200 + s, (496u16 << 7) | 1);
            lspc.write_vram(0x8400 + s, 360u16 << 7);
        }
        lspc.write_vram(0x8000 + 97, 0x0FFF);
        lspc.write_vram(0x8200 + 97, (496u16 << 7) | 1);
        lspc.write_vram(0x8400 + 97, 16u16 << 7);
        lspc.write_vram(97 * 64, 1);
        lspc.write_vram(97 * 64 + 1, 1 << 8);

        let mut c_tiles = vec![0u8; 256];
        c_tiles[128 + 64] = 0x01;
        c_tiles[128 + 65] = 0x01;

        let off = 16 * 4;
        // At stock 96-sprite hardware cap, sprite 97 is dropped.
        lspc.render_scanline(0, &c_tiles, &[]);
        assert_eq!(&lspc.framebuffer()[off..off + 3], &[0, 0, 0]);

        // Uncapped (381): sprite 97 renders bright green.
        lspc.set_max_sprites_per_line(MAX_SPRITES);
        lspc.render_scanline(0, &c_tiles, &[]);
        assert!(lspc.framebuffer()[off + 1] > 240);

        // Restoring stock 96 drops sprite 97 again.
        lspc.set_max_sprites_per_line(MAX_SPRITES_PER_LINE);
        lspc.render_scanline(0, &c_tiles, &[]);
        assert_eq!(&lspc.framebuffer()[off..off + 3], &[0, 0, 0]);
    }
}
