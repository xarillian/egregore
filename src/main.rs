#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! CLI entry point for the Egregore software factory.

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use egregore::labels;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(_) => ExitCode::FAILURE,
    }
}

fn run() -> io::Result<ExitCode> {
    let mut args = env::args();
    let _program = args.next();
    let command = args.next();
    let extra = args.next();

    match (command.as_deref(), extra.as_deref()) {
        (None | Some("--help" | "-h"), _) => {
            write_usage(&mut io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        (Some("--version" | "-V"), None) => {
            writeln!(io::stdout().lock(), "egregore {VERSION}")?;
            Ok(ExitCode::SUCCESS)
        }
        (Some("labels"), None) => {
            write_labels(&mut io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        (Some(other), _) => {
            let mut stderr = io::stderr().lock();
            writeln!(stderr, "Unknown command or unexpected arguments: {other}")?;
            write_usage(&mut stderr)?;
            Ok(ExitCode::from(2))
        }
    }
}

fn write_usage(out: &mut impl Write) -> io::Result<()> {
    writeln!(
        out,
        "\
Usage: egregore <COMMAND>

Commands:
  labels      Print canonical egregore:* and priority GitHub labels

Options:
  -h, --help     Print help
  -V, --version  Print version"
    )
}

fn write_labels(out: &mut impl Write) -> io::Result<()> {
    for spec in labels::canonical_labels() {
        writeln!(out, "{:<26} #{:<6} {}", spec.name, spec.color, spec.description)?;
    }
    Ok(())
}
