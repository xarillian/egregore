//! The checks of `ui/`, a Cargo workspace of its own.

use crate::runner::{Invocation, Result, Runner, run};

/// Checks the format of the window's code, then runs its tests.
pub(crate) fn check(runner: &dyn Runner) -> Result<()> {
    // `--all` would also check the vendored crates.
    let packages = ["-p", "herdr-app", "-p", "herdr-shell", "-p", "terminal"];
    run(runner, &cargo(["fmt", "--manifest-path", "ui/Cargo.toml"]).args(packages).args(["--", "--check"]))?;
    run(runner, &cargo(["test", "--manifest-path", "ui/Cargo.toml", "--workspace", "--locked"]))
}

fn cargo<const N: usize>(args: [&str; N]) -> Invocation {
    Invocation::new("cargo", args)
}
