//! Shared headless visual-diff, shader-extraction, and sweep reporting helpers for emuforge
//! WebAssembly compare labs.
//!
//! Lets any console's compare lab (such as `n64emu-wasm-compare`, `ps1emu-wasm-compare`,
//! `dsemu-wasm-compare`, or future 3D WASM cores) execute the literal WGSL/GLSL shaders from its
//! browser `<emu>-gpu.mjs` plugin programmatically on a native GPU without browser automation,
//! align and compare reference vs candidate RGBA frames, write 3-panel visual diff triptychs, and
//! print ranked PSNR summary tables across a ROM library.

#![forbid(unsafe_code)]

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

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
}
