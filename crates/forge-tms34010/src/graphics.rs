//! Hardware graphics, PixBlt, line-drawing, windowing, and TMS34020 graphics extensions
//! for [`Tms34010`].

use crate::{Bus, Tms34010, breg, control, int_bit, io_reg, st};

/// Result of a single-pixel window check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowAction {
    /// Proceed with writing the pixel.
    Draw,
    /// Skip writing this pixel without error (clipped or pick-only).
    Skip,
    /// Window violation interrupt triggered (`W == 2`); abort multi-pixel instruction.
    AbortViolation,
}

impl Tms34010 {
    /// Effective pixel size in bits (`1, 2, 4, 8, 16`, or `32` on TMS34020).
    #[inline]
    pub(crate) fn pixel_size(&self) -> u32 {
        let raw = self.io[io_reg::PSIZE] & 0x3F;
        match raw {
            1 | 2 | 4 | 8 | 16 => u32::from(raw),
            32 if self.model.is_34020() => 32,
            _ => 1,
        }
    }

    /// Mask covering `psize` low bits.
    #[inline]
    const fn pixel_mask(psize: u32) -> u32 {
        if psize >= 32 { u32::MAX } else { (1u32 << psize) - 1 }
    }

    /// Active 32-bit plane mask (`1` = write-protected bit plane, `0` = writable).
    #[inline]
    fn plane_mask(&self) -> u32 {
        let lo = u32::from(self.io[io_reg::PMASK]);
        if self.model.is_34020() {
            lo | (u32::from(self.io[io_reg::PMASKH]) << 16)
        } else {
            lo | (lo << 16)
        }
    }

    /// Convert packed XY coordinate `[Y:X]` to linear bit address using conversion factor `conv`
    /// (`CONVDP` or `CONVSP`), `OFFSET` (`B4`), and `PSIZE`.
    ///
    /// Per SPVU001B, `CONV = 16 + LMO(pitch_16) = 31 - log2(pitch)`, so the Y bit-shift is
    /// `31 - (conv & 0x1F)` (e.g. pitch `0x1000` -> `LMO = 19` -> shift `12`).
    #[inline]
    pub(crate) fn xy_to_linear(&self, xy: u32, conv: u16) -> u32 {
        let x = (xy as u16) as i16 as i32;
        let y = ((xy >> 16) as u16) as i16 as i32;
        let psize = self.pixel_size() as i32;
        let conv_low = u32::from(conv & 0x1F);
        let y_shift = 31u32.wrapping_sub(conv_low) & 0x1F;
        let y_bits = (y.wrapping_shl(y_shift)) as u32;
        let x_bits = x.wrapping_mul(psize) as u32;
        self.b[breg::OFFSET].wrapping_add(y_bits).wrapping_add(x_bits)
    }

    /// Convert signed `(x, y)` coordinates to linear bit address using `conv`.
    #[inline]
    fn coords_to_linear(&self, x: i32, y: i32, conv: u16) -> u32 {
        let psize = self.pixel_size() as i32;
        let conv_low = u32::from(conv & 0x1F);
        let y_shift = 31u32.wrapping_sub(conv_low) & 0x1F;
        let y_bits = (y.wrapping_shl(y_shift)) as u32;
        let x_bits = x.wrapping_mul(psize) as u32;
        self.b[breg::OFFSET].wrapping_add(y_bits).wrapping_add(x_bits)
    }

    /// Extract window bounds `(xmin, ymin, xmax, ymax)` from `WSTART` (`B5`) and `WEND` (`B6`).
    #[inline]
    const fn window_bounds(&self) -> (i32, i32, i32, i32) {
        let wstart = self.b[breg::WSTART];
        let wend = self.b[breg::WEND];
        let xmin = (wstart as u16) as i16 as i32;
        let ymin = ((wstart >> 16) as u16) as i16 as i32;
        let xmax = (wend as u16) as i16 as i32;
        let ymax = ((wend >> 16) as u16) as i16 as i32;
        (xmin, ymin, xmax, ymax)
    }

    /// Test whether `(x, y)` lies inside `[WSTART..=WEND]`.
    #[inline]
    const fn point_in_window(&self, x: i32, y: i32) -> bool {
        let (xmin, ymin, xmax, ymax) = self.window_bounds();
        x >= xmin && x <= xmax && y >= ymin && y <= ymax
    }

    /// Compute the `CPW` Cohen-Sutherland outcode for XY point `xy` against `WSTART`/`WEND`.
    #[inline]
    pub(crate) fn compute_cpw(&self, xy: u32) -> u32 {
        let x = (xy as u16) as i16 as i32;
        let y = ((xy >> 16) as u16) as i16 as i32;
        let (xmin, ymin, xmax, ymax) = self.window_bounds();
        let mut code = 0u32;
        if x < xmin {
            code |= 0x0020;
        }
        if x > xmax {
            code |= 0x0040;
        }
        if y < ymin {
            code |= 0x0080;
        }
        if y > ymax {
            code |= 0x0100;
        }
        code
    }

    /// Evaluate window checking for a single pixel `(x, y)` per `CONTROL.W[1:0]`.
    #[inline]
    fn check_single_pixel_window(&mut self, x: i32, y: i32) -> WindowAction {
        let w_mode = (self.io[io_reg::CONTROL] & control::W_MASK) >> 6;
        match w_mode {
            0 => WindowAction::Draw,
            1 => {
                // Window hit / pick: set V if inside, never write pixel.
                if self.point_in_window(x, y) {
                    self.st |= st::V;
                }
                WindowAction::Skip
            }
            2 => {
                // Window violation interrupt on miss.
                if self.point_in_window(x, y) {
                    WindowAction::Draw
                } else {
                    self.st |= st::V;
                    self.io[io_reg::INTPEND] |= int_bit::WV;
                    WindowAction::AbortViolation
                }
            }
            _ => {
                // W == 3: active window clipping.
                if self.point_in_window(x, y) { WindowAction::Draw } else { WindowAction::Skip }
            }
        }
    }

    /// Apply one of the 22 TMS34010 pixel processing operations (`PPOP` `0..=21`).
    #[inline]
    fn apply_ppop(ppop: u16, src: u32, dst: u32, pmask_val: u32) -> u32 {
        let s = src & pmask_val;
        let d = dst & pmask_val;
        let res = match ppop {
            0 => s,
            1 => s & d,
            2 => s & !d,
            3 => 0,
            4 => s | !d,
            5 => !(s ^ d),
            6 => !d,
            7 => !(s | d),
            8 => s | d,
            9 => d,
            10 => s ^ d,
            11 => !s & d,
            12 => pmask_val,
            13 => !s | d,
            14 => !(s & d),
            15 => !s,
            16 => s.wrapping_add(d),
            17 => {
                let sum = u64::from(s) + u64::from(d);
                if sum > u64::from(pmask_val) { pmask_val } else { sum as u32 }
            }
            18 => d.wrapping_sub(s),
            19 => d.saturating_sub(s),
            20 => s.min(d),
            21 => s.max(d),
            _ => s,
        };
        res & pmask_val
    }

    /// Write a single pixel at linear bit address `dst_addr`, applying `PPOP`, optional
    /// result transparency (`check_transparency`), and `PMASK` plane protection.
    #[inline]
    pub(crate) fn write_pixel_linear<B: Bus>(
        &mut self,
        bus: &mut B,
        dst_addr: u32,
        src_pixel: u32,
        psize: u32,
        check_transparency: bool,
    ) {
        let ctrl = self.io[io_reg::CONTROL];
        let ppop = (ctrl & control::PPOP_MASK) >> 10;
        let transparent = check_transparency && (ctrl & control::T) != 0;
        let p_mask = Self::pixel_mask(psize);
        let plane_mask = self.plane_mask() & p_mask;

        // With DPYCTL.SRT set, a pixel written to VRAM is a transfer from the shift register, with no
        // read before it.
        if self.shift_register_cycles() {
            if transparent && src_pixel & p_mask == 0 {
                return;
            }
            if bus.shiftreg_write(Self::pixel_cycle(dst_addr, psize)) {
                return;
            }
        }

        // Fast path: replace (PPOP=0), no plane mask protection.
        if ppop == 0 && plane_mask == 0 {
            let s = src_pixel & p_mask;
            if transparent && s == 0 {
                return;
            }
            self.write_field(bus, dst_addr, psize, s);
            return;
        }

        let old_dst = self.read_field(bus, dst_addr, psize, false);
        let processed = Self::apply_ppop(ppop, src_pixel, old_dst, p_mask);
        if transparent && processed == 0 {
            return;
        }
        let final_px = (old_dst & plane_mask) | (processed & !plane_mask);
        self.write_field(bus, dst_addr, psize, final_px);
    }

    /// Whether rows of pixels can be written in whole words: they are replaced, with no plane protected
    /// and no shift-register transfer.
    #[inline]
    fn writes_words(&self, psize: u32) -> bool {
        psize <= 16
            && self.io[io_reg::CONTROL] & control::PPOP_MASK == 0
            && self.plane_mask() & Self::pixel_mask(psize) == 0
            && !self.shift_register_cycles()
    }

    /// The bits of those pixels of `psize` bits in `word` that are not 0.
    #[inline(always)]
    const fn opaque_bits(word: u16, psize: u32) -> u16 {
        let mut any = word;
        if psize > 1 {
            any |= any >> 1;
        }
        if psize > 2 {
            any |= any >> 2;
        }
        if psize > 4 {
            any |= any >> 4;
        }
        if psize > 8 {
            any |= any >> 8;
        }
        match psize {
            1 => any,
            2 => (any & 0x5555) * 0x3,
            4 => (any & 0x1111) * 0xF,
            8 => (any & 0x0101) * 0xFF,
            _ => (any & 1) * 0xFFFF,
        }
    }

    /// Copies `pixels` pixels from bit address `from` to `to`, the leftmost ones' addresses, from the right
    /// when `back`. Each destination word is written once, as the processor's bus does it.
    fn copy_row<B: Bus>(&mut self, bus: &mut B, from: u32, to: u32, pixels: u32, back: bool) {
        let psize = self.pixel_size();
        let bits = pixels * psize;
        // Where a row is copied over its own source less than a word away, each pixel is the next one's
        // source.
        let apart = if back { from.wrapping_sub(to) } else { to.wrapping_sub(from) };
        if !self.writes_words(psize) || (1..16).contains(&apart) {
            for n in 0..pixels {
                let at = if back { pixels - 1 - n } else { n } * psize;
                let pixel = self.read_pixel(bus, from.wrapping_add(at), psize);
                self.write_pixel_linear(bus, to.wrapping_add(at), pixel, psize, true);
            }
            return;
        }
        let transparent = self.io[io_reg::CONTROL] & control::T != 0;
        let mut left = bits;
        while left > 0 {
            let (at, width) = if back {
                let end = to.wrapping_add(left) & 15;
                let width = if end == 0 { 16 } else { end }.min(left);
                (left - width, width)
            } else {
                let at = bits - left;
                (at, (16 - (to.wrapping_add(at) & 15)).min(left))
            };
            let word = self.read_field(bus, from.wrapping_add(at), width, false) as u16;
            let place = to.wrapping_add(at);
            let mask = if transparent {
                Self::opaque_bits(word, psize)
            } else {
                (0xFFFF_u32 >> (16 - width)) as u16
            };
            let shift = place & 15;
            self.write_masked_word(bus, place & !15, mask << shift, word << shift);
            left -= width;
        }
    }

    /// Fills `pixels` pixels from bit address `to` on with `color`.
    fn fill_row<B: Bus>(&mut self, bus: &mut B, to: u32, pixels: u32, color: u32) {
        let psize = self.pixel_size();
        if !self.writes_words(psize) {
            for n in 0..pixels {
                self.write_pixel_linear(bus, to.wrapping_add(n * psize), color, psize, true);
            }
            return;
        }
        let pixel = color & Self::pixel_mask(psize);
        if pixel == 0 && self.io[io_reg::CONTROL] & control::T != 0 {
            return;
        }
        let word = match psize {
            1 => pixel * 0xFFFF,
            2 => pixel * 0x5555,
            4 => pixel * 0x1111,
            8 => pixel * 0x0101,
            _ => pixel,
        } as u16;
        let bits = pixels * psize;
        let mut at = 0;
        while at < bits {
            let place = to.wrapping_add(at);
            let shift = place & 15;
            let width = (16 - shift).min(bits - at);
            let mask = ((0xFFFF_u32 >> (16 - width)) as u16) << shift;
            self.write_masked_word(bus, place & !15, mask, word & mask);
            at += width;
        }
    }

    /// The columns of `dx` from `x0` on, to the left when `back`, that line `y` shows: the leftmost and
    /// their number. Only window mode 3 cuts.
    fn shown(&self, w_mode: u16, x0: i32, y: i32, dx: i32, back: bool) -> Option<(i32, u32)> {
        let (mut left, mut right) = if back { (x0 - dx + 1, x0) } else { (x0, x0 + dx - 1) };
        if w_mode == 3 {
            let (xmin, ymin, xmax, ymax) = self.window_bounds();
            if y < ymin || y > ymax {
                return None;
            }
            left = left.max(xmin);
            right = right.min(xmax);
        }
        (left <= right).then(|| (left, (right - left + 1) as u32))
    }

    /// Reads a pixel for an instruction that moves one.
    #[inline]
    pub(crate) fn read_pixel<B: Bus>(&mut self, bus: &mut B, addr: u32, psize: u32) -> u32 {
        if self.shift_register_cycles() && bus.shiftreg_read(Self::pixel_cycle(addr, psize)) {
            return 0;
        }
        self.read_field(bus, addr, psize, false)
    }

    /// The address of a pixel's bus cycle: a 32-bit pixel has one of its own.
    #[inline]
    const fn pixel_cycle(addr: u32, psize: u32) -> u32 {
        if psize == 32 { addr } else { addr & !15 }
    }

    /// Whether `DPYCTL.SRT` turns pixel cycles into shift-register transfers.
    #[inline]
    fn shift_register_cycles(&self) -> bool {
        self.io[io_reg::DPYCTL] & crate::dpyctl::SRT != 0
    }

    /// Execute `PIXT Rs, *Rd, XY` (`0xF000`), `PIXT *Rs, XY, Rd` (`0xF200`),
    /// `PIXT *Rs, XY, *Rd, XY` (`0xF400`), `PIXT Rs, *Rd` (`0xF800`),
    /// `PIXT *Rs, Rd` (`0xFA00`), `PIXT *Rs, *Rd` (`0xFC00`).
    pub(crate) fn exec_pixt<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        b_file: bool,
        rs: usize,
        rd: usize,
    ) -> u32 {
        let psize = self.pixel_size();
        let src_val = self.reg(b_file, rs);
        let dst_val = self.reg(b_file, rd);
        let convdp = self.io[io_reg::CONVDP];
        let convsp = self.io[io_reg::CONVSP];

        match mode {
            0 => {
                // PIXT Rs, *Rd, XY
                let x = (dst_val as u16) as i16 as i32;
                let y = ((dst_val >> 16) as u16) as i16 as i32;
                if matches!(self.check_single_pixel_window(x, y), WindowAction::Draw) {
                    let addr = self.coords_to_linear(x, y, convdp);
                    self.write_pixel_linear(bus, addr, src_val, psize, true);
                }
            }
            1 => {
                // PIXT *Rs, XY, Rd
                let addr = self.xy_to_linear(src_val, convdp);
                let px = self.read_pixel(bus, addr, psize);
                self.set_reg(b_file, rd, px);
                self.st = if px != 0 { self.st | st::V } else { self.st & !st::V };
            }
            2 => {
                // PIXT *Rs, XY, *Rd, XY
                let x = (dst_val as u16) as i16 as i32;
                let y = ((dst_val >> 16) as u16) as i16 as i32;
                if matches!(self.check_single_pixel_window(x, y), WindowAction::Draw) {
                    let src_addr = self.xy_to_linear(src_val, convsp);
                    let px = self.read_pixel(bus, src_addr, psize);
                    let dst_addr = self.coords_to_linear(x, y, convdp);
                    self.write_pixel_linear(bus, dst_addr, px, psize, true);
                }
            }
            4 => {
                // PIXT Rs, *Rd (Linear)
                self.write_pixel_linear(bus, dst_val, src_val, psize, true);
            }
            5 => {
                // PIXT *Rs, Rd (Linear)
                let px = self.read_pixel(bus, src_val, psize);
                self.set_reg(b_file, rd, px);
                self.st = if px != 0 { self.st | st::V } else { self.st & !st::V };
            }
            6 => {
                // PIXT *Rs, *Rd (Linear to Linear)
                let px = self.read_pixel(bus, src_val, psize);
                self.write_pixel_linear(bus, dst_val, px, psize, true);
            }
            _ => {}
        }
        // Writing takes 2 cycles and reading 4; a pixel given by X and Y takes 2 more.
        match mode {
            4 => 2,
            0 | 5 | 6 => 4,
            _ => 6,
        }
    }

    /// Execute `DRAV Rs, Rd` (`0xF600`): draw `COLOR1` at XY `Rd`, then `Rd = ADDXY(Rs, Rd)`.
    pub(crate) fn exec_drav<B: Bus>(
        &mut self,
        bus: &mut B,
        b_file: bool,
        rs: usize,
        rd: usize,
    ) -> u32 {
        let psize = self.pixel_size();
        let step = self.reg(b_file, rs);
        let pos = self.reg(b_file, rd);
        let x = (pos as u16) as i16 as i32;
        let y = ((pos >> 16) as u16) as i16 as i32;
        if matches!(self.check_single_pixel_window(x, y), WindowAction::Draw) {
            let addr = self.coords_to_linear(x, y, self.io[io_reg::CONVDP]);
            let color1 = self.b[breg::COLOR1];
            self.write_pixel_linear(bus, addr, color1, psize, true);
        }
        let nx = (pos as u16).wrapping_add(step as u16);
        let ny = ((pos >> 16) as u16).wrapping_add((step >> 16) as u16);
        self.set_reg(b_file, rd, u32::from(nx) | (u32::from(ny) << 16));
        6
    }

    /// Execute `LINE 0` (`0xDF1A`), `LINE 1` (`0xDF9A`), or TMS34020 `FLINE 0/1`.
    pub(crate) fn exec_line<B: Bus>(&mut self, bus: &mut B, z_flag: bool) -> u32 {
        let psize = self.pixel_size();
        let convdp = self.io[io_reg::CONVDP];
        let color1 = self.b[breg::COLOR1];
        let dydx = self.b[breg::DYDX];
        let a = i32::from((dydx & 0xFFFF) as u16);
        let b = i32::from((dydx >> 16) as u16);
        let inc1 = self.b[breg::INC1];
        let inc2 = self.b[breg::INC2];
        let inc1_x = (inc1 as u16) as i16 as i32;
        let inc1_y = ((inc1 >> 16) as u16) as i16 as i32;
        let inc2_x = (inc2 as u16) as i16 as i32;
        let inc2_y = ((inc2 >> 16) as u16) as i16 as i32;

        let mut d = self.b[breg::SADDR] as i32;
        let mut count = self.b[breg::COUNT] & 0xFFFF;
        let mut x = (self.b[breg::DADDR] as u16) as i16 as i32;
        let mut y = ((self.b[breg::DADDR] >> 16) as u16) as i16 as i32;
        let mut pixels_drawn = 0u32;

        let w_mode = (self.io[io_reg::CONTROL] & control::W_MASK) >> 6;
        if w_mode == 1 {
            self.st &= !st::V;
        }

        while count > 0 {
            match self.check_single_pixel_window(x, y) {
                WindowAction::Draw => {
                    let addr = self.coords_to_linear(x, y, convdp);
                    self.write_pixel_linear(bus, addr, color1, psize, true);
                }
                WindowAction::Skip => {}
                WindowAction::AbortViolation => {
                    break;
                }
            }

            let diag = if z_flag { d > 0 } else { d >= 0 };
            if diag {
                x = x.wrapping_add(inc1_x);
                y = y.wrapping_add(inc1_y);
                d = d.wrapping_add(2 * b - 2 * a);
            } else {
                x = x.wrapping_add(inc2_x);
                y = y.wrapping_add(inc2_y);
                d = d.wrapping_add(2 * b);
            }

            count -= 1;
            pixels_drawn += 1;
        }

        self.b[breg::SADDR] = d as u32;
        self.b[breg::DADDR] = u32::from(x as u16) | (u32::from(y as u16) << 16);
        self.b[breg::COUNT] = (self.b[breg::COUNT] & 0xFFFF_0000) | count;
        (pixels_drawn * 2).max(1)
    }

    /// Cycles of one row of `pixels` pixels written from bit address `to`. `source` is what reading the
    /// source adds to each destination word.
    ///
    /// The bus is 16 bits wide. A whole word that is replaced is written in 2 cycles, one that is
    /// only partly covered is read before, and transparency or another pixel operation reads and tests
    /// each word. The numbers are measured on MAME 0.289 running Battletoads and Exterminator.
    fn row_cycles(&self, to: u32, pixels: u32, source: u32) -> u32 {
        let ctrl = self.io[io_reg::CONTROL];
        let (whole, part) = if ctrl & control::T != 0 {
            (8, 6)
        } else if ctrl & control::PPOP_MASK != 0 {
            (4, 6)
        } else {
            (2, 4)
        };
        let start = to & 15;
        let end = start + pixels * self.pixel_size();
        let words = end.div_ceil(16);
        let parts = if words <= 1 {
            u32::from(end - start < 16) * words
        } else {
            u32::from(start != 0) + u32::from(end & 15 != 0)
        };
        (words - parts) * (whole + source) + parts * (part + source)
    }

    /// As [`Self::row_cycles`], for a row that a 1-bit source is expanded into.
    fn expand_cycles(&self, to: u32, pixels: u32) -> u32 {
        let words = ((to & 15) + pixels * self.pixel_size()).div_ceil(16);
        words * 4 + words / 2 * 2
    }

    /// Execute `FILL L` (`0x0FC0`) or TMS34020 `VFILL L`.
    pub(crate) fn exec_fill_l<B: Bus>(&mut self, bus: &mut B, color: u32) -> u32 {
        let dydx = self.b[breg::DYDX];
        let dx = dydx & 0xFFFF;
        let dy = dydx >> 16;
        if dx == 0 || dy == 0 {
            return 4;
        }
        let dptch = self.b[breg::DPTCH];
        let mut row_addr = self.b[breg::DADDR];
        let cycles = self.row_cycles(row_addr, dx, 0);
        for _ in 0..dy {
            self.fill_row(bus, row_addr, dx, color);
            row_addr = row_addr.wrapping_add(dptch);
        }
        self.b[breg::DADDR] = row_addr;
        6 + cycles * dy
    }

    /// Execute `FILL XY` (`0x0FE0`), TMS34020 `VFILL XY`, or `TFILL XY`.
    pub(crate) fn exec_fill_xy<B: Bus>(&mut self, bus: &mut B, color: u32) -> u32 {
        let convdp = self.io[io_reg::CONVDP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let daddr = self.b[breg::DADDR];
        let x0 = (daddr as u16) as i16 as i32;
        let y0 = ((daddr >> 16) as u16) as i16 as i32;

        let w_mode = (self.io[io_reg::CONTROL] & control::W_MASK) >> 6;
        let (xmin, ymin, xmax, ymax) = self.window_bounds();

        match w_mode {
            1 => {
                // Pick mode: set V = 1 if rectangle intersects window, draw nothing.
                let x1 = x0 + dx - 1;
                let y1 = y0 + dy - 1;
                let intersects = x0 <= xmax && x1 >= xmin && y0 <= ymax && y1 >= ymin;
                if intersects {
                    self.st |= st::V;
                } else {
                    self.st &= !st::V;
                }
                return 4;
            }
            2 => {
                // Violation interrupt if any pixel extends outside window.
                let x1 = x0 + dx - 1;
                let y1 = y0 + dy - 1;
                if x0 < xmin || x1 > xmax || y0 < ymin || y1 > ymax {
                    self.st |= st::V;
                    self.io[io_reg::INTPEND] |= int_bit::WV;
                    return 4;
                }
                self.st &= !st::V;
            }
            3 => {
                // Pre-clip rectangle to window.
                let cx0 = x0.max(xmin);
                let cy0 = y0.max(ymin);
                let cx1 = (x0 + dx - 1).min(xmax);
                let cy1 = (y0 + dy - 1).min(ymax);
                if cx0 > cx1 || cy0 > cy1 {
                    self.st |= st::V;
                    return 4;
                }
                self.st &= !st::V;
                let first = self.coords_to_linear(cx0, cy0, convdp);
                let cycles = self.row_cycles(first, (cx1 - cx0 + 1) as u32, 0);
                for y in cy0..=cy1 {
                    let addr = self.coords_to_linear(cx0, y, convdp);
                    self.fill_row(bus, addr, (cx1 - cx0 + 1) as u32, color);
                }
                let final_y = (y0 + dy) as u16;
                self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
                return 8 + cycles * (cy1 - cy0 + 1) as u32;
            }
            _ => {}
        }

        let first = self.coords_to_linear(x0, y0, convdp);
        let cycles = self.row_cycles(first, dx as u32, 0);
        for row in 0..dy {
            let addr = self.coords_to_linear(x0, y0 + row, convdp);
            self.fill_row(bus, addr, dx as u32, color);
        }
        let final_y = (y0 + dy) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        8 + cycles * dy as u32
    }

    /// Execute TMS34020 `PFILL XY` (Pattern Fill XY using `B13` / `PATTRN` 32-bit pattern).
    pub(crate) fn exec_pfill_xy<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let convdp = self.io[io_reg::CONVDP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }
        let daddr = self.b[breg::DADDR];
        let x0 = (daddr as u16) as i16 as i32;
        let y0 = ((daddr >> 16) as u16) as i16 as i32;
        let pattrn = self.b[breg::PATTRN];
        let color0 = self.b[breg::COLOR0];
        let color1 = self.b[breg::COLOR1];
        let transparent = (self.io[io_reg::CONTROL] & control::T) != 0;
        let mut count = 0u32;

        for row in 0..dy {
            let y = y0 + row;
            for col in 0..dx {
                let x = x0 + col;
                match self.check_single_pixel_window(x, y) {
                    WindowAction::Draw => {
                        let bit = (pattrn >> ((x as u32) & 31)) & 1;
                        if bit == 0 {
                            if !transparent {
                                let addr = self.coords_to_linear(x, y, convdp);
                                self.write_pixel_linear(bus, addr, color0, psize, false);
                            }
                        } else {
                            let addr = self.coords_to_linear(x, y, convdp);
                            self.write_pixel_linear(bus, addr, color1, psize, false);
                        }
                        count += 1;
                    }
                    WindowAction::Skip => {}
                    WindowAction::AbortViolation => return 4 + count,
                }
            }
        }
        let final_y = (y0 + dy) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        4 + count
    }

    /// Execute `PIXBLT L, L` (`0x0F00`).
    pub(crate) fn exec_pixblt_l_l<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let dydx = self.b[breg::DYDX];
        let dx = dydx & 0xFFFF;
        let dy = dydx >> 16;
        if dx == 0 || dy == 0 {
            return 4;
        }
        let ctrl = self.io[io_reg::CONTROL];
        let pbh = (ctrl & control::PBH) != 0;
        let pbv = (ctrl & control::PBV) != 0;
        let sptch = self.b[breg::SPTCH];
        let dptch = self.b[breg::DPTCH];
        let mut s_row = self.b[breg::SADDR];
        let mut d_row = self.b[breg::DADDR];

        let first = if pbh { d_row.wrapping_sub(dx * psize) } else { d_row };
        let cycles = self.row_cycles(first, dx, 2);
        for _ in 0..dy {
            let width = if pbh { dx * psize } else { 0 };
            self.copy_row(bus, s_row.wrapping_sub(width), d_row.wrapping_sub(width), dx, pbh);
            if pbv {
                s_row = s_row.wrapping_sub(sptch);
                d_row = d_row.wrapping_sub(dptch);
            } else {
                s_row = s_row.wrapping_add(sptch);
                d_row = d_row.wrapping_add(dptch);
            }
        }
        self.b[breg::SADDR] = s_row;
        self.b[breg::DADDR] = d_row;
        9 + cycles * dy
    }

    /// Execute `PIXBLT L, XY` (`0x0F20`).
    pub(crate) fn exec_pixblt_l_xy<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let convdp = self.io[io_reg::CONVDP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let ctrl = self.io[io_reg::CONTROL];
        let pbh = (ctrl & control::PBH) != 0;
        let pbv = (ctrl & control::PBV) != 0;
        let w_mode = (ctrl & control::W_MASK) >> 6;
        let sptch = self.b[breg::SPTCH];
        let daddr = self.b[breg::DADDR];
        let x0 = (daddr as u16) as i16 as i32;
        let y0 = ((daddr >> 16) as u16) as i16 as i32;
        let y_step = if pbv { -1 } else { 1 };

        if !self.precheck_rect_window(w_mode, (x0, y0), (dx, dy), pbh, pbv) {
            return 0;
        }

        let mut s_row = self.b[breg::SADDR];
        let cycles = self.window_blt_cycles(w_mode, (x0, y0), (dx, dy), pbh, pbv, false);
        for row in 0..dy {
            let y = y0 + row * y_step;
            if let Some((left, pixels)) = self.shown(w_mode, x0, y, dx, pbh) {
                // Going left, the source ends where the row begins.
                let skipped = if pbh { left - x0 - 1 } else { left - x0 };
                let from = s_row.wrapping_add((skipped * psize as i32) as u32);
                let to = self.coords_to_linear(left, y, convdp);
                self.copy_row(bus, from, to, pixels, pbh);
            }
            s_row = if pbv { s_row.wrapping_sub(sptch) } else { s_row.wrapping_add(sptch) };
        }
        self.b[breg::SADDR] = s_row;
        let final_y = (y0 + dy * y_step) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        cycles
    }

    /// Execute `PIXBLT XY, L` (`0x0F40`).
    pub(crate) fn exec_pixblt_xy_l<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let convsp = self.io[io_reg::CONVSP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let ctrl = self.io[io_reg::CONTROL];
        let pbh = (ctrl & control::PBH) != 0;
        let pbv = (ctrl & control::PBV) != 0;
        let dptch = self.b[breg::DPTCH];
        let saddr = self.b[breg::SADDR];
        let sx0 = (saddr as u16) as i16 as i32;
        let sy0 = ((saddr >> 16) as u16) as i16 as i32;
        let y_step = if pbv { -1 } else { 1 };

        let mut d_row = self.b[breg::DADDR];
        let first = if pbh { d_row.wrapping_sub(dx as u32 * psize) } else { d_row };
        let cycles = self.row_cycles(first, dx as u32, 2);
        for row in 0..dy {
            let sy = sy0 + row * y_step;
            let (left, to) = if pbh {
                (sx0 - dx + 1, d_row.wrapping_sub(dx as u32 * psize))
            } else {
                (sx0, d_row)
            };
            let from = self.coords_to_linear(left, sy, convsp);
            self.copy_row(bus, from, to, dx as u32, pbh);
            d_row = if pbv { d_row.wrapping_sub(dptch) } else { d_row.wrapping_add(dptch) };
        }
        let final_sy = (sy0 + dy * y_step) as u16;
        self.b[breg::SADDR] = u32::from(sx0 as u16) | (u32::from(final_sy) << 16);
        self.b[breg::DADDR] = d_row;
        9 + cycles * dy as u32
    }

    /// Execute `PIXBLT XY, XY` (`0x0F60`).
    pub(crate) fn exec_pixblt_xy_xy<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let convsp = self.io[io_reg::CONVSP];
        let convdp = self.io[io_reg::CONVDP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let ctrl = self.io[io_reg::CONTROL];
        let pbh = (ctrl & control::PBH) != 0;
        let pbv = (ctrl & control::PBV) != 0;
        let w_mode = (ctrl & control::W_MASK) >> 6;
        let saddr = self.b[breg::SADDR];
        let daddr = self.b[breg::DADDR];
        let sx0 = (saddr as u16) as i16 as i32;
        let sy0 = ((saddr >> 16) as u16) as i16 as i32;
        let dx0 = (daddr as u16) as i16 as i32;
        let dy0 = ((daddr >> 16) as u16) as i16 as i32;
        let y_step = if pbv { -1 } else { 1 };

        if !self.precheck_rect_window(w_mode, (dx0, dy0), (dx, dy), pbh, pbv) {
            return 0;
        }

        let cycles = self.window_blt_cycles(w_mode, (dx0, dy0), (dx, dy), pbh, pbv, false);
        for row in 0..dy {
            let sy = sy0 + row * y_step;
            let ty = dy0 + row * y_step;
            if let Some((left, pixels)) = self.shown(w_mode, dx0, ty, dx, pbh) {
                let from = self.coords_to_linear(sx0 + left - dx0, sy, convsp);
                let to = self.coords_to_linear(left, ty, convdp);
                self.copy_row(bus, from, to, pixels, pbh);
            }
        }
        let final_sy = (sy0 + dy * y_step) as u16;
        let final_dy = (dy0 + dy * y_step) as u16;
        self.b[breg::SADDR] = u32::from(sx0 as u16) | (u32::from(final_sy) << 16);
        self.b[breg::DADDR] = u32::from(dx0 as u16) | (u32::from(final_dy) << 16);
        cycles
    }

    /// Execute `PIXBLT B, L` (`0x0F80`) or TMS34020 `VBLT B, L`.
    pub(crate) fn exec_pixblt_b_l<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let dydx = self.b[breg::DYDX];
        let dx = dydx & 0xFFFF;
        let dy = dydx >> 16;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let transparent = (self.io[io_reg::CONTROL] & control::T) != 0;
        let color0 = self.b[breg::COLOR0];
        let color1 = self.b[breg::COLOR1];
        let sptch = self.b[breg::SPTCH];
        let dptch = self.b[breg::DPTCH];
        let mut s_row = self.b[breg::SADDR];
        let mut d_row = self.b[breg::DADDR];

        let cycles = self.expand_cycles(d_row, dx);
        for _ in 0..dy {
            let mut sa = s_row;
            let mut da = d_row;
            for _ in 0..dx {
                let bit = self.read_field(bus, sa, 1, false);
                if bit == 0 {
                    if !transparent {
                        self.write_pixel_linear(bus, da, color0, psize, false);
                    }
                } else {
                    self.write_pixel_linear(bus, da, color1, psize, false);
                }
                sa = sa.wrapping_add(1);
                da = da.wrapping_add(psize);
            }
            s_row = s_row.wrapping_add(sptch);
            d_row = d_row.wrapping_add(dptch);
        }
        self.b[breg::SADDR] = s_row;
        self.b[breg::DADDR] = d_row;
        8 + cycles * dy
    }

    /// Execute `PIXBLT B, XY` (`0x0FA0`).
    pub(crate) fn exec_pixblt_b_xy<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
        let convdp = self.io[io_reg::CONVDP];
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        if dx == 0 || dy == 0 {
            return 4;
        }

        let ctrl = self.io[io_reg::CONTROL];
        let transparent = (ctrl & control::T) != 0;
        let w_mode = (ctrl & control::W_MASK) >> 6;
        let color0 = self.b[breg::COLOR0];
        let color1 = self.b[breg::COLOR1];
        let sptch = self.b[breg::SPTCH];
        let daddr = self.b[breg::DADDR];
        let x0 = (daddr as u16) as i16 as i32;
        let y0 = ((daddr >> 16) as u16) as i16 as i32;

        if !self.precheck_rect_window(w_mode, (x0, y0), (dx, dy), false, false) {
            return 0;
        }

        let mut s_row = self.b[breg::SADDR];
        let cycles = self.window_blt_cycles(w_mode, (x0, y0), (dx, dy), false, false, true);
        for row in 0..dy {
            let y = y0 + row;
            let mut sa = s_row;
            for col in 0..dx {
                let x = x0 + col;
                if w_mode != 3 || self.point_in_window(x, y) {
                    let bit = self.read_field(bus, sa, 1, false);
                    if bit == 0 {
                        if !transparent {
                            let da = self.coords_to_linear(x, y, convdp);
                            self.write_pixel_linear(bus, da, color0, psize, false);
                        }
                    } else {
                        let da = self.coords_to_linear(x, y, convdp);
                        self.write_pixel_linear(bus, da, color1, psize, false);
                    }
                }
                sa = sa.wrapping_add(1);
            }
            s_row = s_row.wrapping_add(sptch);
        }
        self.b[breg::SADDR] = s_row;
        let final_y = (y0 + dy) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        cycles
    }

    /// Cycles of a `PIXBLT` to XY, whose rectangle the window cuts when `w_mode` is 3.
    fn window_blt_cycles(
        &self,
        w_mode: u16,
        origin: (i32, i32),
        size: (i32, i32),
        pbh: bool,
        pbv: bool,
        expand: bool,
    ) -> u32 {
        let (x0, y0) = origin;
        let (dx, dy) = size;
        let (mut left, mut right) = if pbh { (x0 - dx + 1, x0) } else { (x0, x0 + dx - 1) };
        let (mut top, mut bottom) = if pbv { (y0 - dy + 1, y0) } else { (y0, y0 + dy - 1) };
        let mut setup = if expand { 8 } else { 9 };
        if w_mode == 3 {
            let (xmin, ymin, xmax, ymax) = self.window_bounds();
            // What the cuts add is measured on Battletoads' scrolling columns.
            setup += u32::from(right > xmax || bottom > ymax) * 6;
            setup += u32::from(left < xmin || top < ymin) * 8;
            (left, right) = (left.max(xmin), right.min(xmax));
            (top, bottom) = (top.max(ymin), bottom.min(ymax));
        }
        let first = self.coords_to_linear(left, top, self.io[io_reg::CONVDP]);
        let pixels = (right - left + 1).max(0) as u32;
        let row = if expand {
            self.expand_cycles(first, pixels)
        } else {
            self.row_cycles(first, pixels, 2)
        };
        setup + row * (bottom - top + 1).max(0) as u32
    }

    /// Pre-check rectangular window bounds for `PIXBLT` variants.
    /// Returns `true` if drawing should proceed, `false` if aborted/clipped-empty/pick-only, which
    /// takes no time in MAME; what it takes on the chip is not known.
    fn precheck_rect_window(
        &mut self,
        w_mode: u16,
        origin: (i32, i32),
        size: (i32, i32),
        pbh: bool,
        pbv: bool,
    ) -> bool {
        if w_mode == 0 {
            return true;
        }
        let (x0, y0) = origin;
        let (dx, dy) = size;
        let (xmin, ymin, xmax, ymax) = self.window_bounds();
        let (rx0, rx1) = if pbh { (x0 - dx + 1, x0) } else { (x0, x0 + dx - 1) };
        let (ry0, ry1) = if pbv { (y0 - dy + 1, y0) } else { (y0, y0 + dy - 1) };

        match w_mode {
            1 => {
                // Pick mode: set V = 1 if intersects window, do not draw.
                if rx0 <= xmax && rx1 >= xmin && ry0 <= ymax && ry1 >= ymin {
                    self.st |= st::V;
                } else {
                    self.st &= !st::V;
                }
                false
            }
            2 => {
                // Window violation interrupt if any part extends outside window.
                if rx0 < xmin || rx1 > xmax || ry0 < ymin || ry1 > ymax {
                    self.st |= st::V;
                    self.io[io_reg::INTPEND] |= int_bit::WV;
                    false
                } else {
                    self.st &= !st::V;
                    true
                }
            }
            _ => {
                // W == 3: clip. If completely outside, set V = 1 and skip.
                if rx0 > xmax || rx1 < xmin || ry0 > ymax || ry1 < ymin {
                    self.st |= st::V;
                    false
                } else {
                    self.st &= !st::V;
                    true
                }
            }
        }
    }

    /// Execute TMS34020 `CLIP` (`0x0870`): pre-clip `DADDR`/`SADDR`/`DYDX` to `[WSTART..=WEND]`.
    pub(crate) fn exec_clip(&mut self) -> u32 {
        let dydx = self.b[breg::DYDX];
        let dx = (dydx & 0xFFFF) as i32;
        let dy = (dydx >> 16) as i32;
        let daddr = self.b[breg::DADDR];
        let x0 = (daddr as u16) as i16 as i32;
        let y0 = ((daddr >> 16) as u16) as i16 as i32;
        let (xmin, ymin, xmax, ymax) = self.window_bounds();

        let cx0 = x0.max(xmin);
        let cy0 = y0.max(ymin);
        let cx1 = (x0 + dx - 1).min(xmax);
        let cy1 = (y0 + dy - 1).min(ymax);

        if dx <= 0 || dy <= 0 || cx0 > cx1 || cy0 > cy1 {
            self.st |= st::V;
            self.b[breg::DYDX] = 0;
            return 4;
        }

        let clip_x = cx0 - x0;
        let clip_y = cy0 - y0;
        let new_dx = (cx1 - cx0 + 1) as u16;
        let new_dy = (cy1 - cy0 + 1) as u16;

        self.b[breg::DADDR] = u32::from(cx0 as u16) | (u32::from(cy0 as u16) << 16);
        self.b[breg::DYDX] = u32::from(new_dx) | (u32::from(new_dy) << 16);
        // Advance SADDR assuming XY coordinates when clipped.
        let saddr = self.b[breg::SADDR];
        let sx = ((saddr as u16) as i16 as i32).wrapping_add(clip_x) as u16;
        let sy = (((saddr >> 16) as u16) as i16 as i32).wrapping_add(clip_y) as u16;
        self.b[breg::SADDR] = u32::from(sx) | (u32::from(sy) << 16);
        self.st &= !st::V;
        6
    }

    /// Execute TMS34020 `BLMOVE S, D` (`0x00F0`): moves as many bits as `B7` (`DYDX`) says from
    /// `B0` (`SADDR`) to `B2` (`DADDR`), with no pixel processing. `S` and `D` only tell the chip that
    /// the addresses are aligned.
    pub(crate) fn exec_blmove<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let mut remaining = self.b[breg::DYDX];
        let mut sa = self.b[breg::SADDR];
        let mut da = self.b[breg::DADDR];
        let mut ops = 0u32;
        while remaining > 0 {
            let chunk = remaining.min(32);
            let val = self.read_field(bus, sa, chunk, false);
            self.write_field(bus, da, chunk, val);
            sa = sa.wrapping_add(chunk);
            da = da.wrapping_add(chunk);
            remaining -= chunk;
            ops += 1;
        }
        self.b[breg::SADDR] = sa;
        self.b[breg::DADDR] = da;
        self.b[breg::DYDX] = remaining;
        4 + ops
    }
}
