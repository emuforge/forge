//! What every emuforge emulator shares.
//!
//! The formats, which the labs, the hub and the workflows all read with
//! this code:
//!
//! - [`data`]: an emulator's compatibility database and what makes it valid;
//! - [`api`]: what the hub publishes and the site reads;
//! - [`report`]: the words results are told in;
//! - [`route`]: the way to a point in a title, replayed with nobody looking.
//!
//! The parts of a lab that do not depend on the console. An emulator adds
//! an adapter that runs a title without a window:
//!
//! - [`command`]: what a live session can be asked to do, a closed list;
//! - [`picture`]: comparing pictures;
//! - [`queue`]: running sessions side by side, each with a time limit;
//! - [`pack`]: a batch's pictures as one file.
#![forbid(unsafe_code)]

pub mod api;
pub mod batch;
pub mod command;
pub mod data;
pub mod pack;
pub mod picture;
pub mod queue;
pub mod report;
pub mod route;
