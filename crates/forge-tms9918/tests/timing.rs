//! Time: frame lengths, the frame flag and `/INT` to the dot, writes in the middle of a line, and
//! drawing late giving the same as drawing dot by dot.

mod common;

use common::*;
use forge_tms9918::{LINE, Vdp, Video};

#[test]
fn an_ntsc_frame_is_262_lines_and_a_pal_one_313() {
    for (video, lines) in [(Video::Ntsc, 262), (Video::Pal, 313)] {
        let mut vdp = Vdp::new(video);
        assert_eq!(vdp.lines(), lines);
        let first = vdp.frame_end();
        assert_eq!(first, 192 * LINE);
        vdp.run_to(first);
        assert_eq!(vdp.frame_end() - first, lines * LINE);
    }
}

#[test]
fn the_frame_flag_rises_with_the_first_dot_of_line_192() {
    for video in [Video::Ntsc, Video::Pal] {
        let flag = 192 * LINE;
        let mut early = Vdp::new(video);
        assert_eq!(early.read_status(flag) & 0x80, 0);
        let mut late = Vdp::new(video);
        assert_eq!(late.read_status(flag + 1) & 0x80, 0x80);
        assert_eq!(late.read_status(flag + 2) & 0x80, 0, "a read clears it");
        let frame = late.frame_length();
        assert_eq!(late.read_status(flag + frame) & 0x80, 0);
        assert_eq!(late.read_status(flag + frame + 1) & 0x80, 0x80);
    }
}

#[test]
fn int_is_low_while_the_frame_flag_and_ie_are_set() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.reg(1, 0xA0);
    let flag = 192 * LINE;
    assert_eq!(rig.vdp.next_int(rig.t), flag + 1);
    assert!(!rig.vdp.int(flag));
    assert!(rig.vdp.int(flag + 1));
    assert!(rig.vdp.int(flag + 5000), "it stays low until the status is read");
    rig.t = flag + 5000;
    rig.status();
    assert!(!rig.vdp.int(rig.t));
    assert_eq!(rig.vdp.next_int(rig.t), flag + rig.vdp.frame_length() + 1);
}

#[test]
fn setting_ie_while_the_frame_flag_is_set_takes_int_low_at_once() {
    let mut rig = Rig::new(Video::Ntsc);
    assert_eq!(rig.vdp.next_int(0), u64::MAX, "IE is clear");
    rig.t = 200 * LINE;
    assert!(!rig.vdp.int(rig.t));
    rig.reg(1, 0xA0);
    assert!(rig.vdp.int(rig.t));
    assert_eq!(rig.vdp.next_int(rig.t), rig.t);
    rig.reg(1, 0x80);
    assert!(!rig.vdp.int(rig.t), "and high again when it is cleared");
}

#[test]
fn a_backdrop_write_shows_from_the_dot_it_is_made_on() {
    let mut rig = Rig::graphics1(4);
    let line = rig.line_start(100);
    rig.control(9);
    // The second byte comes at the start of the dot of x = 50.
    rig.t = line + 2 * (13 + 50);
    rig.control(0x87);
    rig.vdp.run_to(rig.vdp.frame_end());
    let p = rig.vdp.picture().pixels.to_vec();
    assert!(row(&p, 100)[..50].iter().all(|&c| c == 4));
    assert!(row(&p, 100)[50..].iter().all(|&c| c == 9));
    assert!(row(&p, 99).iter().all(|&c| c == 4));
    assert!(row(&p, 101).iter().all(|&c| c == 9));
}

/// A frame in which line 100 sees a write of name 1 to column 20 of its tile row, made at
/// `offset` clocks into the line, and the picture of that frame.
fn name_write_in_line_100(offset: u64) -> Vec<u8> {
    let mut rig = Rig::graphics1(4);
    rig.write(PATTERNS + 8, &[0xFF; 8]);
    rig.write(COLOURS, &[0xF0]);
    let line = rig.line_start(100);
    rig.control((NAMES + 12 * 32 + 20) as u8);
    rig.control(0x40 | ((NAMES + 12 * 32 + 20) >> 8) as u8);
    rig.vdp.write_data(1, line + offset);
    rig.vdp.run_to(rig.vdp.frame_end());
    rig.vdp.picture().pixels.to_vec()
}

#[test]
fn a_memory_write_lands_in_the_first_cpu_slot_two_microseconds_after_it() {
    // Column 20's name is read at dot 160. The CPU's slots in a graphics line are at dots 2, 34,
    // ... 130, 162: a write 22 clocks before dot 130 lands there, in time for column 20.
    let p = name_write_in_line_100(2 * 130 - 22);
    assert!(row(&p, 100)[160..168].iter().all(|&c| c == 15));
    assert!(row(&p, 99)[160..168].iter().all(|&c| c == 4));
    // One dot later it waits for dot 162, after the name was read: it shows from line 101.
    let p = name_write_in_line_100(2 * 131 - 22);
    assert!(row(&p, 100)[160..168].iter().all(|&c| c == 4));
    assert!(row(&p, 101)[160..168].iter().all(|&c| c == 15));
}

/// A small random number generator, so that the test is the same each time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Data(u8),
    Control(u8),
    Read,
    Status,
}

/// Accesses at random times over several frames: mostly memory writes into the tables, and
/// register writes that change modes, sizes and colours in the middle of lines.
fn ops(seed: u64, frames: u64, video: Video) -> Vec<(u64, Op)> {
    let mut random = Random(seed);
    let mut ops = Vec::new();
    let mut t = 0;
    // Set up: 16K, tables as in the other tests, random memory, then the display on.
    let set = |ops: &mut Vec<(u64, Op)>, t: &mut u64, op| {
        ops.push((*t, op));
        *t += 40;
    };
    for (r, v) in [(1, 0x80), (0, 0), (2, 6), (3, 0xFF), (4, 3), (5, 0x36), (6, 7), (7, 0x14)] {
        set(&mut ops, &mut t, Op::Control(v));
        set(&mut ops, &mut t, Op::Control(0x80 | r));
    }
    set(&mut ops, &mut t, Op::Control(0));
    set(&mut ops, &mut t, Op::Control(0x40));
    for i in 0..0x4000u64 {
        let b = random.next() as u8;
        // Sprite positions mostly on the screen, and few ends of the list.
        let b = if (0x1B00..0x1B80).contains(&i) && i % 4 == 0 { b % 200 } else { b };
        set(&mut ops, &mut t, Op::Data(b));
    }
    set(&mut ops, &mut t, Op::Control(0xE3));
    set(&mut ops, &mut t, Op::Control(0x81));
    let frame = 684 * if video == Video::Pal { 313 } else { 262 };
    let end = t + frames * frame;
    while t < end {
        t += 1 + random.below(3000);
        match random.below(10) {
            0..=3 => {
                let address = [0x1800, 0x2000, 0x1B00, 0x3800, 0x0000][random.below(5) as usize]
                    + random.below(0x300) as u16;
                ops.push((t, Op::Control(address as u8)));
                t += 1 + random.below(60);
                ops.push((t, Op::Control(0x40 | (address >> 8) as u8)));
                for _ in 0..random.below(4) {
                    t += 1 + random.below(60);
                    ops.push((t, Op::Data(random.next() as u8)));
                }
            }
            4..=6 => {
                let (r, v) = match random.below(6) {
                    0 => (0, random.below(4) as u8),
                    1 => (
                        1,
                        [0xE0, 0xE1, 0xE2, 0xE3, 0xE8, 0xF0, 0xA0, 0xF8][random.below(8) as usize],
                    ),
                    2 => (7, random.next() as u8),
                    3 => (3, random.next() as u8),
                    4 => (4, random.next() as u8),
                    _ => (5, 0x36),
                };
                ops.push((t, Op::Control(v)));
                t += 1 + random.below(60);
                ops.push((t, Op::Control(0x80 | r)));
            }
            7 => ops.push((t, Op::Read)),
            _ => ops.push((t, Op::Status)),
        }
    }
    ops
}

/// What a VDP gave: every read, and every finished picture with the time it was looked at.
fn play(video: Video, ops: &[(u64, Op)], dot_by_dot: bool) -> (Vec<u8>, Vec<Vec<u8>>, Vdp) {
    let mut vdp = Vdp::new(video);
    let mut reads = Vec::new();
    let mut pictures = Vec::new();
    let mut now = 0;
    for &(t, op) in ops {
        while vdp.frame_end() <= t {
            let end = vdp.frame_end();
            if dot_by_dot {
                while now < end {
                    now += 1;
                    vdp.run_to(now);
                }
            }
            vdp.run_to(end);
            pictures.push(vdp.picture().pixels.to_vec());
        }
        if dot_by_dot {
            while now < t {
                now += 1;
                vdp.run_to(now);
            }
        }
        reads.push(u8::from(vdp.int(t)));
        match op {
            Op::Data(v) => vdp.write_data(v, t),
            Op::Control(v) => vdp.write_control(v, t),
            Op::Read => reads.push(vdp.read_data(t)),
            Op::Status => reads.push(vdp.read_status(t)),
        }
        now = now.max(t);
    }
    (reads, pictures, vdp)
}

fn state(vdp: &mut Vdp) -> Vec<u8> {
    use forge_state::{StateIo, Stateful};
    let mut io = StateIo::save();
    vdp.state(&mut io);
    io.into_bytes()
}

#[test]
fn drawing_late_gives_the_same_pictures_reads_and_state_as_drawing_dot_by_dot() {
    for (seed, video) in [(1, Video::Ntsc), (2, Video::Pal), (3, Video::Ntsc)] {
        let ops = ops(seed, 6, video);
        let (lazy_reads, lazy_pictures, mut lazy) = play(video, &ops, false);
        let (step_reads, step_pictures, mut step) = play(video, &ops, true);
        assert_eq!(lazy_reads, step_reads, "seed {seed}");
        assert_eq!(lazy_pictures.len(), step_pictures.len());
        for (i, (a, b)) in lazy_pictures.iter().zip(&step_pictures).enumerate() {
            assert!(a == b, "seed {seed}: picture {i} differs");
        }
        // The same moment: a save does not catch up, and the lazy one may not have drawn up to the
        // last access (a write to memory waits for the drawing).
        let end = ops.last().unwrap().0;
        lazy.run_to(end);
        step.run_to(end);
        assert_eq!(state(&mut lazy), state(&mut step), "seed {seed}");
        // The pictures are not all the same: something was drawn.
        let last = lazy_pictures.last().unwrap();
        assert!(last.iter().any(|&c| c != last[0]), "seed {seed}");
    }
}
