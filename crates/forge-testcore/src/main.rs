//! The test core's own program: the standalone app, with `--core` and `--control` as every
//! core's has them.

use std::process::ExitCode;

fn main() -> ExitCode {
    forge_app::standalone::main(&forge_testcore::EMULATOR)
}
