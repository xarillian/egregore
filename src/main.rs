//! Binary entry point delegating to `egregore::cli`.

use std::process::ExitCode;

fn main() -> ExitCode {
    egregore::cli::run()
}
