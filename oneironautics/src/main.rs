//! Binary entry point for `oneironautics`.

use std::process::ExitCode;

fn main() -> ExitCode {
    oneironautics::cli::run()
}
