//! Savestates.

use forge_state::{StateIo, Stateful, state_struct};

use crate::{Fetched, HEIGHT, NO_ACCESS, Pending, READ, Search, Shift, Sprite, Vdp, WIDTH, WRITE};

state_struct!(Fetched { name, colour, latched, pattern });
state_struct!(Shift { pattern, colours, text });
state_struct!(Search { count, list, done });
state_struct!(Sprite { row, x, name, tag, pattern, size, mag });
state_struct!(Pending { kind, address, value, time });

/// The version of the `VDP ` section.
const VERSION: u32 = 1;

impl Stateful for Vdp {
    /// The `VDP ` section: the hardware, where it is in the frame, and one picture. In the
    /// picture's lines (before line 192) that is the picture being drawn; after them, the finished
    /// one. Which chip it is is there too, and has to be the same.
    ///
    /// Saving does not catch up: the same moment gives the same state only after
    /// [`Vdp::run_to`].
    fn state(&mut self, io: &mut StateIo) {
        // Writes that wait for the drawing are not saved: a save puts them in memory first, by
        // drawing up to the last of them, and a load drops them.
        if io.loading() {
            self.queue = crate::Writes::default();
        } else if let Some(last) = self.queue.last_time() {
            self.catch_up(last);
        }
        io.section(*b"VDP ", VERSION, |io, _| {
            let mut pal = u8::from(self.video == crate::Video::Pal);
            pal.state(io);
            if io.loading() && pal != u8::from(self.video == crate::Video::Pal) {
                io.fail("the state is of the other video standard");
                return;
            }
            let Vdp {
                video: _,
                vram,
                regs,
                frame_flag,
                fifth_flag,
                collision,
                fifth_number,
                second,
                first,
                address,
                buffer,
                pending,
                // Empty here: see above.
                queue: _,
                time,
                line: _,
                dot: _,
                fetched,
                shift,
                search,
                next,
                next_count,
                shown,
                shown_count,
                sprite_line: _,
                drawing: _,
                finished: _,
            } = self;
            io.bytes(&mut vram[..]);
            regs.state(io);
            frame_flag.state(io);
            fifth_flag.state(io);
            collision.state(io);
            fifth_number.state(io);
            second.state(io);
            first.state(io);
            address.state(io);
            buffer.state(io);
            pending.state(io);
            time.state(io);
            fetched.state(io);
            shift.state(io);
            search.state(io);
            next.state(io);
            next_count.state(io);
            shown.state(io);
            shown_count.state(io);
            if io.loading() {
                if io.failed().is_some() {
                    return;
                }
                if !self.is_sane() {
                    io.fail("the VDP has values that it cannot have");
                    return;
                }
                self.place();
                self.make_sprite_line();
            }
            let picture = if usize::from(self.line) < HEIGHT {
                &mut self.drawing
            } else {
                &mut self.finished
            };
            io.bytes(&mut picture[..WIDTH * HEIGHT]);
            if io.loading() && picture.iter().any(|&c| c > 15) {
                io.fail("the picture has a colour that it cannot have");
            }
        });
    }
}

impl Vdp {
    /// Whether loaded values are ones that it can have.
    fn is_sane(&self) -> bool {
        let regs = self.regs.iter().zip(crate::KEPT).all(|(&r, kept)| r & !kept == 0);
        let pending = match self.pending.kind {
            NO_ACCESS => true,
            READ | WRITE => self.pending.time >= self.time && self.pending.address < 0x4000,
            _ => false,
        };
        regs && pending
            && self.fifth_number < 32
            && self.address < 0x4000
            && self.time.is_multiple_of(2)
            && self.search.count <= 4
            && self.search.list.iter().all(|&s| s < 32)
            && self.next_count <= 4
            && self.shown_count <= 4
    }
}
