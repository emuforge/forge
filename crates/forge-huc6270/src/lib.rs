//! Hudson Soft's HuC6270 video display controller ([`vdc::Vdc`]) and HuC6260 video colour encoder
//! ([`vce::Vce`]), as in the PC Engine and Data East's Battle Rangers board.
//!
//! pcemu's own implementation (MPL-2.0), moved here so that other machines share it. Its sources
//! are in pcemu's `ATTRIBUTION.md`; the main one is Charles MacDonald's *PC Engine Technical
//! Documentation*.

#![forbid(unsafe_code)]

pub mod vce;
pub mod vdc;
