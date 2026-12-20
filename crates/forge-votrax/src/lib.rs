//! Votrax SC-01 phoneme speech synthesizer.
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Master clocks in one output sample.
pub const CLOCKS_PER_SAMPLE: u32 = 18;

/// The chip.
#[derive(Clone, Debug, Default)]
pub struct Sc01 {
    phone: u8,
    inflection: u8,
    left: u32,
}

impl Sc01 {
    /// The chip at power on.
    #[must_use]
    pub fn new() -> Self {
        Self { phone: 0x3F, ..Self::default() }
    }
    /// Latches a phoneme.
    pub fn write(&mut self, phone: u8) {
        self.phone = phone & 0x3F;
        self.left = 3000;
    }
    /// The two pitch pins.
    pub fn set_inflection(&mut self, inflection: u8) {
        self.inflection = inflection & 3;
    }
    /// The A/R pin: ready for a phoneme.
    #[must_use]
    pub fn request(&self) -> bool {
        self.left == 0
    }
    /// Samples until [`Self::request`] turns true, if it is not.
    #[must_use]
    pub fn samples_to_request(&self) -> Option<u32> {
        (self.left > 0).then_some(self.left)
    }
    /// The next sample.
    pub fn sample(&mut self) -> i16 {
        self.left = self.left.saturating_sub(1);
        0
    }
}

impl Stateful for Sc01 {
    fn state(&mut self, io: &mut StateIo) {
        self.phone.state(io);
        self.inflection.state(io);
        self.left.state(io);
    }
}
