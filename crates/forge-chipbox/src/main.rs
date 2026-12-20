//! `chipbox CHIP LOG ROM OUT SAMPLES`: plays a log of register writes through one of forge's sound
//! chips and writes what it gives, as interleaved little-endian 16-bit stereo at the chip's own rate.
//!
//! A line of LOG is `SAMPLE BANK REGISTER VALUE`, the first decimal and the others hexadecimal; its
//! write comes before that sample. ROM is the chip's sample memory, or `-`. `tools/chipbox.py` writes
//! the log of a test, plays the same writes into MAME's chip, and compares the two. To add a chip, give
//! it a line in [`chip`].

use std::process::ExitCode;

use forge_hc55516::Hc55516;
use forge_konami_snd::{K007232, K053260, K054539};
use forge_oki6295::Oki6295;
use forge_opl::{Opl, OplVariant};
use forge_ym2149::Ym2149;
use forge_ym2151::Ym2151;
use forge_ym2203::Ym2203;
use forge_ym2610::Ym2610;
use forge_ym2612::Ym2612;

/// The names that [`chip`] knows.
const CHIPS: &str = "ay8910 hc55516 k007232 k053260 k054539 msm6295 ym2149 ym2151 ym2203 ym2610 \
                     ym2612 ym3526 ym3812 y8950 ymf262";

/// A write to register `.1` of bank `.0`.
type Write = (u8, u16, u8);

/// What a chip does with a write, or without one the sample it gives next.
type Chip = Box<dyn FnMut(Option<Write>, &[u8]) -> (i16, i16)>;

/// A chip whose writes and samples are these two functions.
fn of<C: 'static>(
    mut chip: C,
    write: impl Fn(&mut C, Write, &[u8]) + 'static,
    sample: impl Fn(&mut C, &[u8]) -> (i16, i16) + 'static,
) -> Chip {
    Box::new(move |w, rom| match w {
        Some(w) => {
            write(&mut chip, w, rom);
            (0, 0)
        }
        None => sample(&mut chip, rom),
    })
}

fn both(s: i16) -> (i16, i16) {
    (s, s)
}

/// The chip of that name. The YM2203's FM is on the left and its SSG on the right, as they leave the
/// chip apart. One sample of an AY-3-8910 is 16 of its clocks.
fn chip(name: &str) -> Option<Chip> {
    let opl = |variant| {
        of(
            Opl::new(variant),
            |c: &mut Opl, (b, r, v), _| c.write_reg(b, r as u8, v),
            |c, rom| c.step_sample_stereo_with_rom(rom),
        )
    };
    let ssg = |chip| {
        of(
            chip,
            |c: &mut Ym2149, (_, r, v), _| c.write(r as u8, v),
            |c, _| {
                c.clock_many(16);
                both((c.output() * 10_000.0) as i16)
            },
        )
    };
    Some(match name {
        "ay8910" => ssg(Ym2149::ay38910()),
        "ym2149" => ssg(Ym2149::new()),
        "hc55516" => of(
            Hc55516::new(),
            |c, (_, _, v), _| {
                c.clock_bit(v & 1 != 0);
            },
            |c, _| both(c.output()),
        ),
        "k007232" => of(
            K007232::new(),
            |c, (_, r, v), rom| c.write(r as u8, v, Some(rom)),
            |c, rom| c.step_sample_stereo(rom),
        ),
        "k053260" => of(
            K053260::new(),
            |c, (_, r, v), rom| c.write(r as u8, v, Some(rom)),
            |c, rom| c.step_sample_stereo(rom),
        ),
        "k054539" => of(
            K054539::new(),
            |c, (_, r, v), rom| c.write(r, v, Some(rom)),
            |c, rom| c.step_sample_stereo(rom),
        ),
        "msm6295" => of(
            Oki6295::new(true),
            |c, (_, _, v), rom| c.write(v, rom),
            |c, rom| c.step_sample_stereo(rom),
        ),
        "ym2151" => {
            of(Ym2151::new(), |c, (_, r, v), _| c.write_reg(r as u8, v), |c, _| c.step_sample())
        }
        "ym2203" => of(
            Ym2203::new(),
            |c, (_, r, v), _| c.write_reg(r as u8, v),
            |c, _| c.step_sample_parts(),
        ),
        "ym2610" => of(
            Ym2610::new(),
            |c, (b, r, v), _| {
                c.write_port(b * 2, r as u8);
                c.write_port(b * 2 + 1, v);
            },
            |c, rom| c.step_sample(rom, rom),
        ),
        "ym2612" => of(
            Ym2612::new(),
            |c, (b, r, v), _| c.write_reg(b, r as u8, v),
            |c, _| c.step_sample_stereo(),
        ),
        "ym3526" => opl(OplVariant::Ym3526),
        "ym3812" => opl(OplVariant::Ym3812),
        "y8950" => opl(OplVariant::Y8950),
        "ymf262" => opl(OplVariant::Ymf262),
        _ => return None,
    })
}

/// The writes of a log, each with the sample it comes before.
fn writes(log: &str) -> Option<Vec<(u64, Write)>> {
    log.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut p = line.split_whitespace();
            let at = p.next()?.parse().ok()?;
            let mut hex = || u16::from_str_radix(p.next()?, 16).ok();
            let (bank, register, value) = (hex()?, hex()?, hex()?);
            Some((at, (u8::try_from(bank).ok()?, register, u8::try_from(value).ok()?)))
        })
        .collect()
}

/// The first `total` samples of `chip` with `log` played into it.
fn play(mut chip: Chip, log: &[(u64, Write)], rom: &[u8], total: u64) -> Vec<(i16, i16)> {
    let mut log = log.iter().peekable();
    (0..total)
        .map(|n| {
            while let Some((_, w)) = log.next_if(|(at, _)| *at <= n) {
                chip(Some(*w), rom);
            }
            chip(None, rom)
        })
        .collect()
}

fn run(args: &[String]) -> Result<(), String> {
    let [name, log, rom, out, total] = args else {
        return Err(format!("usage: chipbox CHIP LOG ROM|- OUT SAMPLES\nchips: {CHIPS}"));
    };
    let chip = chip(name).ok_or_else(|| format!("no chip {name}; there are {CHIPS}"))?;
    let read = |path: &str| std::fs::read(path).map_err(|e| format!("{path}: {e}"));
    let text = String::from_utf8(read(log)?).map_err(|e| format!("{log}: {e}"))?;
    let log = writes(&text).ok_or_else(|| format!("{log}: not a log of writes"))?;
    let rom = if rom == "-" { Vec::new() } else { read(rom)? };
    let total = total.parse().map_err(|e| format!("{total}: {e}"))?;
    let bytes: Vec<u8> = play(chip, &log, &rom, total)
        .into_iter()
        .flat_map(|(l, r)| [l.to_le_bytes(), r.to_le_bytes()].concat())
        .collect();
    std::fs::write(out, bytes).map_err(|e| format!("{out}: {e}"))
}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_chip_that_is_named_is_there_and_silent_without_writes() {
        for name in CHIPS.split_whitespace() {
            let chip = chip(name).unwrap_or_else(|| panic!("{name}"));
            let out = play(chip, &[], &[0; 0x1000], 200);
            assert!(out.iter().all(|(l, r)| l.abs() < 64 && r.abs() < 64), "{name}");
        }
        assert!(chip("ym0000").is_none());
    }

    #[test]
    fn a_write_comes_before_the_sample_that_its_line_names() {
        let log = writes("100 0 7 3e\n100 0 0 80\n100 0 8 f\n").unwrap();
        let out = play(chip("ay8910").unwrap(), &log, &[], 2_000);
        let first = out.iter().position(|(l, _)| *l != 0).unwrap();
        assert!((100..400).contains(&first), "{first}");
        assert!(writes("100 0 7").is_none());
    }
}
