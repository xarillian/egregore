//! The commands for `ui/`, a Cargo workspace of its own.

use clap::Subcommand;

use crate::runner::{Invocation, Result, Runner, run};

/// Commands for the window in `ui/`.
#[derive(Debug, Subcommand)]
pub(crate) enum Task {
    /// Check the format of the window's code, then run its tests
    Check,
    /// Test the bundled mods, and check the command reference (needs Bun)
    Mods,
    /// Regenerate the command reference in `ui/docs/commands.md` (needs Bun)
    Docs,
    /// Regenerate the mod API declarations in `ui/api/`
    Api {
        /// Also record them as released, unless they break mods without a new version (needs Bun)
        #[arg(long)]
        bless: bool,
    },
    /// Regenerate the third-party license notices (needs Bun and cargo-about)
    Notices,
}

impl Task {
    pub(crate) fn run(&self, runner: &dyn Runner) -> Result<()> {
        self.invocations().iter().try_for_each(|invocation| run(runner, invocation))
    }

    fn invocations(&self) -> Vec<Invocation> {
        match self {
            // `--all` would also check path dependencies outside the workspace, such as `rquickjs-compat`.
            Self::Check => vec![
                cargo("fmt").args(["-p", "egregore-ui", "-p", "herdr-shell", "-p", "terminal", "--", "--check"]),
                cargo("test").args(["--workspace", "--locked"]),
            ],
            Self::Mods => vec![bun_install(), bun("test:scripts"), build(), bun("scripts/docs.ts").arg("check")],
            Self::Docs => vec![build(), bun("scripts/docs.ts").arg("generate")],
            Self::Api { bless: false } => vec![write_api("update_api_baseline")],
            Self::Api { bless: true } => vec![
                write_api("update_api_baseline"),
                bun_install(),
                bun("scripts/api-version.ts"),
                write_api("bless_api_baseline"),
            ],
            Self::Notices => vec![bun("scripts/notices.ts")],
        }
    }
}

/// Returns the command for one of the ignored tests in `ui/tests/api_lock.rs` that write declarations.
fn write_api(writer: &str) -> Invocation {
    cargo("test").args(["--locked", "--test", "api_lock", writer, "--", "--ignored"])
}

fn bun_install() -> Invocation {
    Invocation::new("bun", ["install", "--cwd=ui", "--frozen-lockfile"])
}

fn build() -> Invocation {
    cargo("build").arg("--locked")
}

fn cargo(subcommand: &str) -> Invocation {
    Invocation::new("cargo", [subcommand, "--manifest-path", "ui/Cargo.toml"])
}

fn bun(script: &str) -> Invocation {
    Invocation::new("bun", ["run", "--cwd=ui", script])
}
