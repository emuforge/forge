//! Serial EEPROMs, the chips that many cartridges keep their saves in. They know no console: a
//! board gives each the levels of the lines it drives, and reads back the one the chip drives.
//!
//! - [`i2c`]: two-wire (I²C) chips, the 24C02 and Xicor's X24C01.
//! - [`microwire`]: the 93C66 on a Microwire bus (CS, CLK, DI and DO).
//! - [`microwire16`]: the 93C46 (and 93C45) in 16-bit words on the same bus.
//!
//! Each rests on its maker's data sheet, named at the top of its module, and each rule names the
//! section it rests on. Writes finish at once, where the chips take milliseconds.

pub mod i2c;
pub mod microwire;
pub mod microwire16;
