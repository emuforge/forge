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
    fn write_pixel_linear<B: Bus>(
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

        // Fast path: replace (PPOP=0), no plane mask protection.
        if ppop == 0 && plane_mask == 0 {
            let s = src_pixel & p_mask;
            if transparent && s == 0 {
                return;
            }
            if psize == 32 && self.shift_register_cycles() && bus.shiftreg_write(dst_addr) {
                return;
            }
            self.write_field(bus, dst_addr, psize, s);
            return;
        }

        // When DPYCTL.SRT is set, VRAM pixel writes perform shift-register-to-memory
        // transfers directly without a read-modify-write cycle.
        if (self.io[io_reg::DPYCTL] & crate::dpyctl::SRT) != 0 {
            let s = src_pixel & p_mask;
            if transparent && s == 0 {
                return;
            }
            let base = dst_addr & !15;
            if bus.shiftreg_write(base) {
                return;
            }
        }

        let old_dst = self.read_field(bus, dst_addr, psize, false);
        let processed = Self::apply_ppop(ppop, src_pixel, old_dst, p_mask);
        if transparent && processed == 0 {
            return;
        }
        let final_px = (old_dst & plane_mask) | (processed & !plane_mask);
        self.write_field(bus, dst_addr, psize, final_px);
    }

    /// Reads a pixel for an instruction that moves one.
    #[inline]
    fn read_pixel<B: Bus>(&mut self, bus: &mut B, addr: u32, psize: u32) -> u32 {
        if psize == 32 && self.shift_register_cycles() {
            // A 32-bit pixel is one bus cycle, so one transfer.
            if bus.shiftreg_read(addr) {
                return 0;
            }
        }
        self.read_field(bus, addr, psize, false)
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
            }
            6 => {
                // PIXT *Rs, *Rd (Linear to Linear)
                let px = self.read_pixel(bus, src_val, psize);
                self.write_pixel_linear(bus, dst_val, px, psize, true);
            }
            _ => {}
        }
        6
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
        4 + pixels_drawn * 2
    }

    /// Execute `FILL L` (`0x0FC0`) or TMS34020 `VFILL L`.
    pub(crate) fn exec_fill_l<B: Bus>(&mut self, bus: &mut B, color: u32) -> u32 {
        let psize = self.pixel_size();
        let dydx = self.b[breg::DYDX];
        let dx = dydx & 0xFFFF;
        let dy = dydx >> 16;
        if dx == 0 || dy == 0 {
            return 4;
        }
        let dptch = self.b[breg::DPTCH];
        let mut row_addr = self.b[breg::DADDR];
        for _ in 0..dy {
            let mut addr = row_addr;
            for _ in 0..dx {
                self.write_pixel_linear(bus, addr, color, psize, true);
                addr = addr.wrapping_add(psize);
            }
            row_addr = row_addr.wrapping_add(dptch);
        }
        self.b[breg::DADDR] = row_addr;
        4 + dx.saturating_mul(dy)
    }

    /// Execute `FILL XY` (`0x0FE0`), TMS34020 `VFILL XY`, or `TFILL XY`.
    pub(crate) fn exec_fill_xy<B: Bus>(&mut self, bus: &mut B, color: u32) -> u32 {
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
                let mut count = 0u32;
                for y in cy0..=cy1 {
                    for x in cx0..=cx1 {
                        let addr = self.coords_to_linear(x, y, convdp);
                        self.write_pixel_linear(bus, addr, color, psize, true);
                        count += 1;
                    }
                }
                let final_y = (y0 + dy) as u16;
                self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
                return 4 + count;
            }
            _ => {}
        }

        let mut count = 0u32;
        for row in 0..dy {
            let y = y0 + row;
            for col in 0..dx {
                let addr = self.coords_to_linear(x0 + col, y, convdp);
                self.write_pixel_linear(bus, addr, color, psize, true);
                count += 1;
            }
        }
        let final_y = (y0 + dy) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        4 + count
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

        for _ in 0..dy {
            let mut sa = s_row;
            let mut da = d_row;
            for _ in 0..dx {
                if pbh {
                    sa = sa.wrapping_sub(psize);
                    da = da.wrapping_sub(psize);
                }
                let px = self.read_field(bus, sa, psize, false);
                self.write_pixel_linear(bus, da, px, psize, true);
                if !pbh {
                    sa = sa.wrapping_add(psize);
                    da = da.wrapping_add(psize);
                }
            }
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
        4 + dx.saturating_mul(dy) * 2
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
        let x_step = if pbh { -1 } else { 1 };
        let y_step = if pbv { -1 } else { 1 };

        if !self.precheck_rect_window(w_mode, (x0, y0), (dx, dy), pbh, pbv) {
            return 4;
        }

        let mut s_row = self.b[breg::SADDR];
        let mut drawn = 0u32;
        for row in 0..dy {
            let y = y0 + row * y_step;
            let mut sa = s_row;
            for col in 0..dx {
                let x = x0 + col * x_step;
                if pbh {
                    sa = sa.wrapping_sub(psize);
                }
                if w_mode != 3 || self.point_in_window(x, y) {
                    let px = self.read_field(bus, sa, psize, false);
                    let da = self.coords_to_linear(x, y, convdp);
                    self.write_pixel_linear(bus, da, px, psize, true);
                    drawn += 1;
                }
                if !pbh {
                    sa = sa.wrapping_add(psize);
                }
            }
            s_row = if pbv { s_row.wrapping_sub(sptch) } else { s_row.wrapping_add(sptch) };
        }
        self.b[breg::SADDR] = s_row;
        let final_y = (y0 + dy * y_step) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        4 + drawn * 2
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
        let x_step = if pbh { -1 } else { 1 };
        let y_step = if pbv { -1 } else { 1 };

        let mut d_row = self.b[breg::DADDR];
        for row in 0..dy {
            let sy = sy0 + row * y_step;
            let mut da = d_row;
            for col in 0..dx {
                let sx = sx0 + col * x_step;
                if pbh {
                    da = da.wrapping_sub(psize);
                }
                let sa = self.coords_to_linear(sx, sy, convsp);
                let px = self.read_field(bus, sa, psize, false);
                self.write_pixel_linear(bus, da, px, psize, true);
                if !pbh {
                    da = da.wrapping_add(psize);
                }
            }
            d_row = if pbv { d_row.wrapping_sub(dptch) } else { d_row.wrapping_add(dptch) };
        }
        let final_sy = (sy0 + dy * y_step) as u16;
        self.b[breg::SADDR] = u32::from(sx0 as u16) | (u32::from(final_sy) << 16);
        self.b[breg::DADDR] = d_row;
        4 + (dx as u32).saturating_mul(dy as u32) * 2
    }

    /// Execute `PIXBLT XY, XY` (`0x0F60`).
    pub(crate) fn exec_pixblt_xy_xy<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let psize = self.pixel_size();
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
        let x_step = if pbh { -1 } else { 1 };
        let y_step = if pbv { -1 } else { 1 };

        if !self.precheck_rect_window(w_mode, (dx0, dy0), (dx, dy), pbh, pbv) {
            return 4;
        }

        let mut drawn = 0u32;
        for row in 0..dy {
            let sy = sy0 + row * y_step;
            let ty = dy0 + row * y_step;
            for col in 0..dx {
                let sx = sx0 + col * x_step;
                let tx = dx0 + col * x_step;
                if w_mode != 3 || self.point_in_window(tx, ty) {
                    let sa = self.coords_to_linear(sx, sy, convsp);
                    let px = self.read_field(bus, sa, psize, false);
                    let da = self.coords_to_linear(tx, ty, convdp);
                    self.write_pixel_linear(bus, da, px, psize, true);
                    drawn += 1;
                }
            }
        }
        let final_sy = (sy0 + dy * y_step) as u16;
        let final_dy = (dy0 + dy * y_step) as u16;
        self.b[breg::SADDR] = u32::from(sx0 as u16) | (u32::from(final_sy) << 16);
        self.b[breg::DADDR] = u32::from(dx0 as u16) | (u32::from(final_dy) << 16);
        4 + drawn * 2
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
        4 + dx.saturating_mul(dy)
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
            return 4;
        }

        let mut s_row = self.b[breg::SADDR];
        let mut drawn = 0u32;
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
                            drawn += 1;
                        }
                    } else {
                        let da = self.coords_to_linear(x, y, convdp);
                        self.write_pixel_linear(bus, da, color1, psize, false);
                        drawn += 1;
                    }
                }
                sa = sa.wrapping_add(1);
            }
            s_row = s_row.wrapping_add(sptch);
        }
        self.b[breg::SADDR] = s_row;
        let final_y = (y0 + dy) as u16;
        self.b[breg::DADDR] = u32::from(x0 as u16) | (u32::from(final_y) << 16);
        4 + drawn
    }

    /// Pre-check rectangular window bounds for `PIXBLT` variants.
    /// Returns `true` if drawing should proceed, `false` if aborted/clipped-empty/pick-only.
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

    /// Execute TMS34020 `BLMOVE M, B` (`0x0080`/`0x00A0`/`0x00C0`/`0x00E0`).
    /// Copies `B7` (`DYDX`, 32-bit bit count) bits from `B0` (`SADDR`) to `B2` (`DADDR`).
    pub(crate) fn exec_blmove<B: Bus>(&mut self, bus: &mut B, use_ppop: bool) -> u32 {
        let mut remaining = self.b[breg::DYDX];
        let mut sa = self.b[breg::SADDR];
        let mut da = self.b[breg::DADDR];
        let psize = self.pixel_size();
        let mut ops = 0u32;

        if use_ppop {
            while remaining >= psize {
                let px = self.read_field(bus, sa, psize, false);
                self.write_pixel_linear(bus, da, px, psize, true);
                sa = sa.wrapping_add(psize);
                da = da.wrapping_add(psize);
                remaining -= psize;
                ops += 1;
            }
        } else {
            while remaining > 0 {
                let chunk = remaining.min(32);
                let val = self.read_field(bus, sa, chunk, false);
                self.write_field(bus, da, chunk, val);
                sa = sa.wrapping_add(chunk);
                da = da.wrapping_add(chunk);
                remaining -= chunk;
                ops += 1;
            }
        }

        self.b[breg::SADDR] = sa;
        self.b[breg::DADDR] = da;
        self.b[breg::DYDX] = remaining;
        4 + ops
    }
}
