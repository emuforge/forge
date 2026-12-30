//! Shared headless visual-diff, non-image interior-pixel diff, draw-op bisection, ROM discovery,
//! gameplay input-script parsing, shader-extraction, and sweep reporting helpers for emuforge
//! WebAssembly compare labs.
//!
//! Lets any console's compare lab (such as `n64emu-wasm-compare`, `dcemu-wasm-compare`,
//! `ps1emu-wasm-compare`, `dsemu-wasm-compare`, or future 3D WASM cores) discover deduplicated
//! ROM/disc libraries, parse `tools/play-inputs.txt` scripts, execute the literal WGSL/GLSL
//! shaders from its browser `<emu>-gpu.mjs` plugin programmatically on a native GPU without
//! browser automation, compare 1x reference vs candidate framebuffers with 3x3 edge-jitter
//! filtering, binary-search (`log2(N)`) the first divergent draw command, write 3-panel visual
//! diff triptychs, and print ranked PSNR summary tables across a ROM library.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

/// Pixel difference metrics between two equal-sized RGBA8 frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DiffMetrics {
    /// Peak Signal-to-Noise Ratio in decibels (`99.0` for identical frames).
    pub psnr_db: f64,
    /// Mean absolute per-channel error in `0..=255`.
    pub mae: f64,
    /// Percentage (`0..=100`) of pixels with max channel error `> 16`.
    pub bad_pixel_pct: f64,
}

/// Per-game ranked summary row for multi-ROM compare sweeps.
#[derive(Clone, Debug)]
pub struct GameReport {
    /// Display name of the game (usually the ROM file stem).
    pub name: String,
    /// Whether the run completed without a core or packet error.
    pub ok: bool,
    /// Diagnostic note (error message or worst-frame summary).
    pub note: String,
    /// Number of non-blank frames compared.
    pub frames_compared: usize,
    /// Lowest PSNR across sampled frames.
    pub min_psnr: f64,
    /// Arithmetic mean PSNR across sampled frames.
    pub avg_psnr: f64,
    /// Frame number of the lowest-PSNR sample.
    pub worst_frame: u64,
    /// MAE of the lowest-PSNR sample.
    pub worst_mae: f64,
    /// Divergent pixel percentage of the lowest-PSNR sample.
    pub worst_bad_pct: f64,
    /// Console-specific trailing metric column (e.g. ops/tris/FB-Tex/CPU speed).
    pub extra: String,
}

/// Extracts a backtick-delimited JavaScript template literal immediately following `marker`
/// (such as `"const WGSL_RDP = /* wgsl */ `"`).
///
/// # Errors
/// Returns an error if `marker` or its closing unescaped backtick is missing.
pub fn extract_js_template(source: &str, marker: &str) -> Result<String, String> {
    let start =
        source.find(marker).ok_or_else(|| format!("marker `{marker}` not found in JS plugin"))?
            + marker.len();
    let rest = &source[start..];
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return Ok(rest[..i].to_owned());
        }
        i += 1;
    }
    Err(format!("unterminated template literal after `{marker}`"))
}

/// Reads a ROM file directly or extracts the first entry matching one of `extensions` (lowercase
/// with leading dot, e.g. `[".z64", ".v64", ".n64"]`) from a `.zip` archive, capped at `max_bytes`.
///
/// # Errors
/// Returns an error if reading the file or extracting a matching ZIP entry fails.
pub fn read_rom_or_zip(
    path: &Path,
    extensions: &[&str],
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if forge_zip::is_zip(&raw) {
        let archive = forge_zip::Archive::open(&raw)
            .map_err(|e| format!("zip open {}: {e}", path.display()))?;
        let idx = archive
            .entries()
            .iter()
            .position(|entry| {
                if entry.is_dir() {
                    return false;
                }
                let lower = entry.name().to_ascii_lowercase();
                extensions.iter().any(|ext| lower.ends_with(ext))
            })
            .ok_or_else(|| format!("no matching ROM inside {}", path.display()))?;
        archive
            .read_entry(idx, max_bytes)
            .map_err(|e| format!("zip extract from {}: {e}", path.display()))
    } else {
        if raw.len() as u64 > max_bytes {
            return Err(format!("{} exceeds {max_bytes} byte limit", path.display()));
        }
        Ok(raw)
    }
}

/// Resamples the normalized `[u0..u1] x [v0..v1]` sub-rectangle of `src` (`sw x sh` RGBA8) to
/// `dw x dh` RGBA8 using bilinear filtering.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn resample_subrect_rgba(
    src: &[u8],
    sw: u32,
    sh: u32,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
    dw: u32,
    dh: u32,
) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    if sw == dw && sh == dh && u0 == 0.0 && u1 == 1.0 && v0 == 0.0 && v1 == 1.0 {
        return src.to_vec();
    }
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for y in 0..dh {
        let v = v0 + ((y as f32 + 0.5) / dh as f32) * (v1 - v0);
        let sy = (v * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..dw {
            let u = u0 + ((x as f32 + 0.5) / dw as f32) * (u1 - u0);
            let sx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let d = ((y * dw + x) * 4) as usize;
            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - fx) + src[i10 + c] as f32 * fx;
                let bot = src[i01 + c] as f32 * (1.0 - fx) + src[i11 + c] as f32 * fx;
                out[d + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out[d + 3] = 255;
        }
    }
    out
}

/// Resamples `src` (`sw x sh` RGBA8) to `dw x dh` RGBA8 using bilinear filtering.
#[must_use]
pub fn resize_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    resample_subrect_rgba(src, sw, sh, 0.0, 1.0, 0.0, 1.0, dw, dh)
}

/// Computes RGB PSNR, MAE, and divergent pixel percentage between two equal-sized RGBA8 frames.
#[must_use]
pub fn compare_rgba(ref_rgba: &[u8], cand_rgba: &[u8]) -> DiffMetrics {
    let pixels = ref_rgba.len().min(cand_rgba.len()) / 4;
    if pixels == 0 {
        return DiffMetrics { psnr_db: 99.0, mae: 0.0, bad_pixel_pct: 0.0 };
    }
    let mut mse_sum = 0.0f64;
    let mut abs_sum = 0.0f64;
    let mut bad = 0u64;
    for i in 0..pixels {
        let o = i * 4;
        let dr = (ref_rgba[o] as i32 - cand_rgba[o] as i32).abs();
        let dg = (ref_rgba[o + 1] as i32 - cand_rgba[o + 1] as i32).abs();
        let db = (ref_rgba[o + 2] as i32 - cand_rgba[o + 2] as i32).abs();
        mse_sum += (dr * dr + dg * dg + db * db) as f64;
        abs_sum += (dr + dg + db) as f64;
        if dr.max(dg).max(db) > 16 {
            bad += 1;
        }
    }
    let mse = mse_sum / (pixels as f64 * 3.0);
    let psnr_db = if mse <= 1e-9 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() };
    let mae = abs_sum / (pixels as f64 * 3.0);
    let bad_pixel_pct = (bad as f64 * 100.0) / pixels as f64;
    DiffMetrics { psnr_db, mae, bad_pixel_pct }
}

/// Returns true if almost every pixel in `rgba` is black (blank transition or uninitialized frame).
#[must_use]
pub fn is_nearly_black(rgba: &[u8]) -> bool {
    let mut non_black = 0usize;
    let pixels = rgba.len() / 4;
    if pixels == 0 {
        return true;
    }
    for i in 0..pixels {
        let o = i * 4;
        if rgba[o] > 8 || rgba[o + 1] > 8 || rgba[o + 2] > 8 {
            non_black += 1;
            if non_black * 200 >= pixels {
                return false;
            }
        }
    }
    true
}

/// Writes a 3-panel side-by-side PNG (`[Reference | Candidate | 4x Amplified Diff Heatmap]`).
///
/// # Errors
/// Returns an error if creating parent directories or writing the PNG fails.
pub fn write_triptych_png(
    path: &Path,
    w: u32,
    h: u32,
    ref_rgba: &[u8],
    cand_rgba: &[u8],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let gap = 4u32;
    let total_w = w * 3 + gap * 2;
    let mut img = vec![0u8; (total_w * h * 4) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let s = (y * w as usize + x) * 4;
            let d0 = (y * total_w as usize + x) * 4;
            let d1 = (y * total_w as usize + (w + gap) as usize + x) * 4;
            let d2 = (y * total_w as usize + (w * 2 + gap * 2) as usize + x) * 4;
            img[d0..d0 + 4].copy_from_slice(&ref_rgba[s..s + 4]);
            img[d1..d1 + 4].copy_from_slice(&cand_rgba[s..s + 4]);

            let dr = (ref_rgba[s] as i32 - cand_rgba[s] as i32).abs();
            let dg = (ref_rgba[s + 1] as i32 - cand_rgba[s + 1] as i32).abs();
            let db = (ref_rgba[s + 2] as i32 - cand_rgba[s + 2] as i32).abs();
            let err = dr.max(dg).max(db);
            img[d2] = (err * 4).min(255) as u8;
            img[d2 + 1] = ((dr + dg + db) * 2 / 3).min(255) as u8;
            img[d2 + 2] = if err > 16 { 220 } else { (err * 2).min(255) as u8 };
            img[d2 + 3] = 255;
        }
        for g in 0..gap as usize {
            let s0 = (y * total_w as usize + w as usize + g) * 4;
            let s1 = (y * total_w as usize + (w * 2 + gap) as usize + g) * 4;
            img[s0..s0 + 4].copy_from_slice(&[64, 64, 64, 255]);
            img[s1..s1 + 4].copy_from_slice(&[64, 64, 64, 255]);
        }
    }

    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), total_w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
    writer.write_image_data(&img).map_err(|e| format!("png write: {e}"))
}

/// Turns a ROM path stem into a filesystem-safe identifier for diff PNG filenames.
#[must_use]
pub fn sanitize_filename(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Prints a ranked PSNR summary table (worst Min-PSNR first) for a completed multi-ROM sweep.
pub fn print_ranked_summary(reports: &mut [GameReport], extra_header: &str) {
    reports.sort_by(|a, b| a.min_psnr.total_cmp(&b.min_psnr));
    println!("\n=== RANKED SUMMARY (WORST MIN-PSNR FIRST) ===");
    println!(
        "{:<40} {:>6} {:>7} {:>7} {:>6} {:>6} {:>6}  {extra_header}",
        "Game", "Frames", "MinPSNR", "AvgPSNR", "MAE", "Bad%", "WrstF"
    );
    for s in reports.iter() {
        let short = &s.name[..s.name.len().min(40)];
        if !s.ok {
            println!("{short:<40} FAILED: {}", s.note);
            continue;
        }
        println!(
            "{short:<40} {:>6} {:>7.2} {:>7.2} {:>6.2} {:>5.1}% {:>6}  {}",
            s.frames_compared,
            s.min_psnr,
            s.avg_psnr,
            s.worst_mae,
            s.worst_bad_pct,
            s.worst_frame,
            s.extra
        );
    }
}

/// Non-image 1x framebuffer and depth comparison summary with 3x3 edge-jitter filtering.
///
/// Designed for fast hardware-vs-WASM GPU accuracy oracles (on CPU via
/// [`compare_rgba_interior_3x3`] or matching the same fields from a GPU compute readback).
/// Counting interior divergent pixels (pixels that do not match any pixel in the reference 3x3
/// neighborhood) filters out benign 1-pixel triangle edge tie-breaking while immediately catching
/// shader, combiner, blending, Z-buffer, texture, clipping, or scissoring errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemDiffStats {
    /// Total pixels compared (`width * height`).
    pub total_pixels: u32,
    /// Pixels whose direct `(x, y)` RGB max-channel error exceeds `rgb_tol`.
    pub total_bad_rgb: u32,
    /// Pixels whose RGB exceeds `rgb_tol` against every pixel in the reference 3x3 neighborhood.
    pub interior_bad_rgb: u32,
    /// Pixels whose depth value diverges outside tolerance (populated by depth-aware oracles).
    pub interior_bad_z: u32,
    /// Maximum per-channel absolute RGB error across all pixels (`0..=255`).
    pub max_rgb_err: u32,
    /// Coordinates `(x, y)` of the first interior RGB mismatch in scanline order, if any.
    pub first_bad_xy: Option<(u32, u32)>,
    /// Coordinates `(x, y)` of the first interior depth mismatch in scanline order, if any.
    pub first_bad_z_xy: Option<(u32, u32)>,
}

impl MemDiffStats {
    /// Returns `true` when zero interior RGB and zero interior depth mismatches were detected.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.interior_bad_rgb == 0 && self.interior_bad_z == 0
    }
}

/// Compares two `w x h` RGBA8 buffers using 3x3 neighborhood edge-jitter filtering.
///
/// A pixel `(x, y)` is counted in [`MemDiffStats::total_bad_rgb`] when its direct max-channel RGB
/// difference exceeds `rgb_tol`. It is counted in [`MemDiffStats::interior_bad_rgb`] only when
/// `cand(x, y)` also exceeds `rgb_tol` against all 9 reference pixels in `[x-1..=x+1, y-1..=y+1]`
/// (clamped to image bounds). This eliminates 1-pixel rasterizer silhouette jitter so automated
/// multi-hundred-game accuracy sweeps focus on real rendering bugs.
#[must_use]
pub fn compare_rgba_interior_3x3(
    ref_rgba: &[u8],
    cand_rgba: &[u8],
    w: u32,
    h: u32,
    rgb_tol: u8,
) -> MemDiffStats {
    let total_pixels = w.saturating_mul(h);
    let expected_bytes = (total_pixels as usize).saturating_mul(4);
    if total_pixels == 0 || ref_rgba.len() < expected_bytes || cand_rgba.len() < expected_bytes {
        return MemDiffStats::default();
    }
    let tol = i32::from(rgb_tol);
    let wi = w as i32;
    let hi = h as i32;
    let mut stats = MemDiffStats { total_pixels, ..MemDiffStats::default() };

    for y in 0..hi {
        for x in 0..wi {
            let idx = ((y * wi + x) * 4) as usize;
            let cr = i32::from(cand_rgba[idx]);
            let cg = i32::from(cand_rgba[idx + 1]);
            let cb = i32::from(cand_rgba[idx + 2]);

            let rr = i32::from(ref_rgba[idx]);
            let rg = i32::from(ref_rgba[idx + 1]);
            let rb = i32::from(ref_rgba[idx + 2]);

            let direct_err = (cr - rr).abs().max((cg - rg).abs()).max((cb - rb).abs());
            if direct_err as u32 > stats.max_rgb_err {
                stats.max_rgb_err = direct_err as u32;
            }
            if direct_err <= tol {
                continue;
            }
            stats.total_bad_rgb += 1;

            let mut matched_neighbor = false;
            'nbr: for dy in -1..=1 {
                let ny = (y + dy).clamp(0, hi - 1);
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = (x + dx).clamp(0, wi - 1);
                    let nidx = ((ny * wi + nx) * 4) as usize;
                    let nr = i32::from(ref_rgba[nidx]);
                    let ng = i32::from(ref_rgba[nidx + 1]);
                    let nb = i32::from(ref_rgba[nidx + 2]);
                    let nerr = (cr - nr).abs().max((cg - ng).abs()).max((cb - nb).abs());
                    if nerr <= tol {
                        matched_neighbor = true;
                        break 'nbr;
                    }
                }
            }

            if !matched_neighbor {
                stats.interior_bad_rgb += 1;
                if stats.first_bad_xy.is_none() {
                    stats.first_bad_xy = Some((x as u32, y as u32));
                }
            }
        }
    }

    stats
}

/// Result of [`bisect_first_divergence`] identifying the exact draw command that introduced a
/// rendering divergence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BisectResult {
    /// Zero-based index of the first offending draw command in `0..total_ops`.
    pub draw_idx: usize,
    /// Divergent pixel count after executing `0..draw_idx` (just before `draw_idx`).
    pub bad_before: u32,
    /// Divergent pixel count after executing `0..=draw_idx` (immediately after `draw_idx`).
    pub bad_after: u32,
    /// Divergent pixel count after executing the full frame (`0..total_ops`).
    pub full_frame_bad: u32,
}

/// Binary-searches (`O(log2(total_ops))`) a frame's draw command list to pinpoint the first draw
/// command that introduces at least `min_jump` divergent pixels over the pre-draw baseline.
///
/// `eval_bad(prefix_len)` replays only the first `prefix_len` draw commands (`0..=total_ops`) on
/// both the reference and candidate renderers and returns the divergent pixel count (typically
/// `interior_bad_rgb + interior_bad_z`).
///
/// Returns `Ok(None)` if `total_ops == 0` or if the full frame does not reach
/// `baseline + min_jump` divergent pixels.
///
/// # Errors
/// Propagates any error returned by `eval_bad`.
pub fn bisect_first_divergence<E>(
    total_ops: usize,
    min_jump: u32,
    mut eval_bad: impl FnMut(usize) -> Result<u32, E>,
) -> Result<Option<BisectResult>, E> {
    if total_ops == 0 {
        return Ok(None);
    }
    let threshold_jump = min_jump.max(1);
    let full_frame_bad = eval_bad(total_ops)?;
    let baseline = eval_bad(0)?;
    let target = baseline.saturating_add(threshold_jump);
    if full_frame_bad < target {
        return Ok(None);
    }

    let mut lo = 0usize;
    let mut hi = total_ops;
    let mut bad_at_lo = baseline;
    let mut bad_at_hi = full_frame_bad;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let bad = eval_bad(mid)?;
        if bad >= target {
            hi = mid;
            bad_at_hi = bad;
        } else {
            lo = mid;
            bad_at_lo = bad;
        }
    }

    Ok(Some(BisectResult {
        draw_idx: lo,
        bad_before: bad_at_lo,
        bad_after: bad_at_hi,
        full_frame_bad,
    }))
}

/// Discovers ROM, disc image, or archive files under `inputs` (files or directories, traversed
/// recursively for directories).
///
/// `extensions` lists accepted file extensions (case-insensitive, with or without a leading dot,
/// e.g. `[".z64", ".v64", ".n64", ".zip"]` or `["chd", "gdi", "cue"]`).
///
/// When `dedupe_region` is `true`, non-retail tags (Beta, Proto, Demo, Unl, Pirate, Sample,
/// Test Program, Action Replay, GameShark) are skipped and at most one canonical retail dump per
/// title stem is kept, preferring `USA > (USA, Europe)/(Japan, USA) > Europe > Japan`, preferring
/// `(Rev N)`, and deprioritizing Kiosk/LodgeNet/Competition/Not for Resale variants.
#[must_use]
pub fn discover_roms(inputs: &[PathBuf], extensions: &[&str], dedupe_region: bool) -> Vec<PathBuf> {
    let norm_exts: Vec<String> = extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();

    let mut raw = Vec::new();
    let mut stack: Vec<PathBuf> = inputs.to_vec();
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            if let Ok(rd) = fs::read_dir(&path) {
                for entry in rd.flatten() {
                    stack.push(entry.path());
                }
            }
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if norm_exts.is_empty() || norm_exts.iter().any(|e| e == &ext) {
                raw.push(path);
            }
        }
    }
    raw.sort();
    if !dedupe_region {
        return raw;
    }

    let mut by_title: BTreeMap<String, (i32, PathBuf)> = BTreeMap::new();
    for path in raw {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let lower = stem.to_ascii_lowercase();
        if lower.contains("(beta")
            || lower.contains("(proto")
            || lower.contains("(demo")
            || lower.contains("(unl)")
            || lower.contains("(test program")
            || lower.contains("(pirate")
            || lower.contains("(sample")
            || lower.contains("action replay")
            || lower.contains("gameshark")
        {
            continue;
        }
        let base = stem.split('(').next().unwrap_or(&stem).trim().to_ascii_lowercase();
        let rank = if stem.contains("(USA)") {
            100
        } else if stem.contains("(Japan, USA)") || stem.contains("(USA, Europe)") {
            90
        } else if stem.contains("(Europe)") {
            70
        } else if stem.contains("(Japan)") {
            50
        } else {
            40
        } + if stem.contains("(Rev ") { 5 } else { 0 }
            - if lower.contains("lodgenet")
                || lower.contains("kiosk")
                || lower.contains("competition")
                || lower.contains("not for resale")
            {
                30
            } else {
                0
            };

        let replace = by_title.get(&base).is_none_or(|(r, _)| rank > *r);
        if replace {
            by_title.insert(base, (rank, path));
        }
    }
    by_title.into_values().map(|(_, p)| p).collect()
}

/// One timed controller input rule parsed from an emulator's `tools/play-inputs.txt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayInputRule {
    /// First frame (inclusive) on which this rule applies.
    pub from: u64,
    /// Last frame (inclusive) on which this rule applies.
    pub to: u64,
    /// Optional repeat interval in frames (when set, input is held for 5 frames each period).
    pub every: Option<u64>,
    /// Bitmask of pressed buttons (bit indices supplied by the caller's button resolver).
    pub buttons: u32,
    /// Optional analog stick `(x, y)` in `-128..=127`.
    pub stick: Option<(i8, i8)>,
}

/// Evaluated player-1 input state returned by [`PlayScript::state_at`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayPadState {
    /// Bitmask of held buttons.
    pub buttons: u32,
    /// Optional analog stick `(x, y)` if active on this frame.
    pub stick: Option<(i8, i8)>,
}

/// Complete timed gameplay input script for one title from `tools/play-inputs.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayScript {
    /// Game title from the `[Title] FRAME` header.
    pub title: String,
    /// Frame at which the game reaches gameplay (`then` rules are relative to this frame).
    pub play_frame: u64,
    /// Parsed input rules for this title.
    pub rules: Vec<PlayInputRule>,
}

impl PlayScript {
    /// Evaluates the combined button bitmask and optional stick position at `frame`.
    #[must_use]
    pub fn state_at(&self, frame: u64) -> PlayPadState {
        let mut state = PlayPadState::default();
        for r in &self.rules {
            if frame >= r.from && frame <= r.to {
                let active = match r.every {
                    Some(ev) => (frame - r.from) % ev < 5,
                    None => true,
                };
                if active {
                    state.buttons |= r.buttons;
                    if let Some(stick) = r.stick {
                        state.stick = Some(stick);
                    }
                }
            }
        }
        state
    }
}

/// Parses the contents of an emulator's `tools/play-inputs.txt` file into per-title scripts.
///
/// `button_bit` maps a button identifier token (such as `"start"`, `"a"`, `"b"`, `"up"`) to its
/// bit index (`0..32`) in [`PlayInputRule::buttons`]. Unknown button tokens are ignored.
#[must_use]
pub fn parse_play_inputs(text: &str, button_bit: impl Fn(&str) -> Option<u32>) -> Vec<PlayScript> {
    let mut scripts: Vec<PlayScript> = Vec::new();
    let mut in_then = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some((title, tail)) = rest.split_once(']') else { continue };
            let play_frame = tail.trim().parse::<u64>().unwrap_or(1800);
            scripts.push(PlayScript {
                title: title.trim().to_string(),
                play_frame,
                rules: Vec::new(),
            });
            in_then = false;
            continue;
        }
        let Some(cur) = scripts.last_mut() else { continue };
        if line == "then" {
            in_then = true;
            continue;
        }
        let Some((span_spec, action)) = line.split_once(':') else { continue };
        let (range_part, every) = if let Some((r, e)) = span_spec.split_once('/') {
            (r, e.parse::<u64>().ok().filter(|&v| v > 0))
        } else {
            (span_spec, None)
        };
        let Some((f_s, t_s)) = range_part.split_once('-') else { continue };
        let (Ok(mut from), Ok(mut to)) = (f_s.parse::<u64>(), t_s.parse::<u64>()) else {
            continue;
        };
        if in_then {
            from = from.saturating_add(cur.play_frame);
            to = to.saturating_add(cur.play_frame);
        }
        let mut buttons = 0u32;
        let mut stick = None;
        if let Some((xs, ys)) = action.split_once(',') {
            if let (Ok(x), Ok(y)) = (xs.trim().parse::<i8>(), ys.trim().parse::<i8>()) {
                stick = Some((x, y));
            }
        } else {
            for tok in action.split('+') {
                let id = tok.trim();
                if let Some(bit) = button_bit(id)
                    && bit < 32
                {
                    buttons |= 1u32 << bit;
                }
            }
        }
        cur.rules.push(PlayInputRule { from, to, every, buttons, stick });
    }
    scripts
}

/// Loads and parses an emulator's `tools/play-inputs.txt` file from disk.
///
/// # Errors
/// Returns an error if reading `path` fails.
pub fn load_play_inputs(
    path: &Path,
    button_bit: impl Fn(&str) -> Option<u32>,
) -> Result<Vec<PlayScript>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_play_inputs(&text, button_bit))
}

/// Finds the [`PlayScript`] matching `game_name` (ignoring trailing No-Intro parenthetical tags
/// like `(USA) (Rev 1)` and comparing case-insensitively).
#[must_use]
pub fn find_play_script<'a>(scripts: &'a [PlayScript], game_name: &str) -> Option<&'a PlayScript> {
    let base = game_name.split('(').next().unwrap_or(game_name).trim().to_ascii_lowercase();
    scripts.iter().find(|s| s.title.to_ascii_lowercase() == base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_js_template_reads_wgsl_block() {
        let src = "const WGSL_RDP = /* wgsl */ `fn main() { let x = 1; }`;\nconst NEXT = `hi`;";
        let got = extract_js_template(src, "const WGSL_RDP = /* wgsl */ `").unwrap();
        assert_eq!(got, "fn main() { let x = 1; }");
    }

    #[test]
    fn compare_rgba_reports_identical_and_divergent_metrics() {
        let a = vec![100u8, 150, 200, 255, 10, 20, 30, 255];
        let m0 = compare_rgba(&a, &a);
        assert_eq!(m0.psnr_db, 99.0);
        assert_eq!(m0.mae, 0.0);
        assert_eq!(m0.bad_pixel_pct, 0.0);

        let b = vec![120u8, 150, 200, 255, 10, 20, 30, 255];
        let m1 = compare_rgba(&a, &b);
        assert!(m1.psnr_db < 35.0 && m1.psnr_db > 20.0);
        assert!((m1.bad_pixel_pct - 50.0).abs() < 1e-6);
    }

    #[test]
    fn resample_subrect_crops_and_resizes_cleanly() {
        // 2x1: left pixel red, right pixel blue.
        let src = [255u8, 0, 0, 255, 0, 0, 255, 255];
        let right = resample_subrect_rgba(&src, 2, 1, 0.5, 1.0, 0.0, 1.0, 1, 1);
        assert_eq!(right, [0, 0, 255, 255]);
    }

    #[test]
    fn compare_rgba_interior_filters_1px_edge_shift_but_catches_interior_bug() {
        // 5x5 image: vertical split at x=2 in ref, shifted by 1px to x=3 in cand.
        let w = 5u32;
        let h = 5u32;
        let mut r = vec![0u8; (w * h * 4) as usize];
        let mut c = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                r[o] = if x < 2 { 200 } else { 20 };
                r[o + 3] = 255;
                c[o] = if x < 3 { 200 } else { 20 };
                c[o + 3] = 255;
            }
        }
        let edge_only = compare_rgba_interior_3x3(&r, &c, w, h, 8);
        assert_eq!(edge_only.total_bad_rgb, 5);
        assert_eq!(edge_only.interior_bad_rgb, 0);
        assert!(edge_only.is_clean());

        // Now corrupt an interior pixel (4, 2) with a color absent from its 3x3 ref neighborhood.
        let bad_o = ((2 * w + 4) * 4) as usize;
        c[bad_o + 1] = 250;
        let with_bug = compare_rgba_interior_3x3(&r, &c, w, h, 8);
        assert_eq!(with_bug.interior_bad_rgb, 1);
        assert_eq!(with_bug.first_bad_xy, Some((4, 2)));
        assert!(!with_bug.is_clean());
    }

    #[test]
    fn bisect_first_divergence_finds_exact_draw_op() {
        // Suppose draw index 37 introduces 42 bad pixels on a frame with 100 draws.
        let mut evals = 0usize;
        let res = bisect_first_divergence::<()>(100, 5, |prefix| {
            evals += 1;
            Ok(if prefix > 37 { 42 } else { 0 })
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            res,
            BisectResult { draw_idx: 37, bad_before: 0, bad_after: 42, full_frame_bad: 42 }
        );
        // Binary search should take O(log2(100)) evaluations (~9 total including endpoints).
        assert!(evals <= 12);

        // Clean frame returns None.
        let clean = bisect_first_divergence::<()>(50, 1, |_| Ok(0)).unwrap();
        assert_eq!(clean, None);
    }

    #[test]
    fn parse_and_match_play_inputs() {
        let text = "\
# Comment
[Super Mario 64] 900
100-120:start
200-240/20:a+b
then
0-60:0,80
";
        let scripts = parse_play_inputs(text, |name| match name {
            "a" => Some(0),
            "b" => Some(1),
            "start" => Some(3),
            _ => None,
        });
        assert_eq!(scripts.len(), 1);
        let sc = find_play_script(&scripts, "Super Mario 64 (USA)").unwrap();
        assert_eq!(sc.play_frame, 900);
        assert_eq!(sc.state_at(110), PlayPadState { buttons: 1 << 3, stick: None });
        assert_eq!(sc.state_at(202), PlayPadState { buttons: 0b11, stick: None });
        assert_eq!(sc.state_at(210), PlayPadState { buttons: 0, stick: None });
        assert_eq!(sc.state_at(930), PlayPadState { buttons: 0, stick: Some((0, 80)) });
    }

    #[test]
    fn discover_roms_deduplicates_regions_and_skips_betas() {
        let base = std::env::temp_dir()
            .join(format!("forge-wasm-compare-discover-{}", std::process::id()));
        let sub = base.join("nested");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&sub).unwrap();
        let names = [
            base.join("Sonic Adventure (Japan).chd"),
            base.join("Sonic Adventure (USA).chd"),
            base.join("Sonic Adventure (USA) (Rev 1).chd"),
            base.join("Sonic Adventure (Beta).chd"),
            sub.join("Crazy Taxi (Europe).chd"),
            base.join("readme.txt"),
        ];
        for p in &names {
            fs::write(p, b"x").unwrap();
        }
        let deduped = discover_roms(std::slice::from_ref(&base), &[".chd"], true);
        let stems: Vec<String> =
            deduped.iter().map(|p| p.file_stem().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(stems, vec!["Crazy Taxi (Europe)", "Sonic Adventure (USA) (Rev 1)"]);

        let all = discover_roms(std::slice::from_ref(&base), &["chd"], false);
        assert_eq!(all.len(), 5);
        let _ = fs::remove_dir_all(&base);
    }
}
