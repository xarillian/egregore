//! `egregore config`: rewrites configuration files that still use removed or reshaped keys, and prints what the
//! schema says about them.

mod migrate;
mod schema;

use std::process::ExitCode;

use clap::Subcommand;

use egregore_domain::error::Result;

#[derive(Subcommand)]
pub(crate) enum ConfigAction {
    /// Rewrite removed or reshaped keys in the machine config, this checkout's project manifest, and the manifest of
    /// each project the machine config lists. Prints the changes, and writes them only with `--write`.
    Migrate(migrate::MigrateArgs),
    /// Print the JSON schema of the machine config or the project manifest.
    Schema(schema::SchemaArgs),
    /// Print what a key means, its type, its default, and the values it accepts, from whichever file has it.
    Explain(schema::ExplainArgs),
}

pub(crate) fn handle_config(action: ConfigAction) -> Result<ExitCode> {
    match action {
        ConfigAction::Migrate(args) => migrate::handle_migrate(&args),
        ConfigAction::Schema(args) => schema::handle_schema(&args),
        ConfigAction::Explain(args) => schema::handle_explain(&args),
    }
}
