//! `egregore config`: rewrites configuration files that still use removed or reshaped keys, prints what the schema says
//! about them, and has an agent propose a project's settings.

mod migrate;
mod propose;
mod schema;
pub(super) mod show;

use std::process::ExitCode;

use clap::Subcommand;

use egregore_factory_rules::error::Result;

#[derive(Subcommand)]
pub(crate) enum ConfigAction {
    /// Rewrite removed or reshaped keys in the machine config, this checkout's project manifest, and the manifest of
    /// each project the machine config lists. Prints the changes, and writes them only with `--write`.
    Migrate(migrate::MigrateArgs),
    /// Print every effective key that starts with a prefix, with the file and line that set it or `default`, and each
    /// role's resolved pool.
    Show(show::ShowArgs),
    /// Print the JSON schema of the machine config, the project manifest, or the file of an archon.
    Schema(schema::SchemaArgs),
    /// Print what a key means, its type, its default, and the values it accepts, from whichever file has it.
    Explain(schema::ExplainArgs),
    /// Ask an agent that reads a project to propose answers to questions about its settings, and print them as JSON.
    /// Writes no setting.
    Propose(propose::ProposeArgs),
}

pub(crate) fn handle_config(action: ConfigAction) -> Result<ExitCode> {
    match action {
        ConfigAction::Migrate(args) => migrate::handle_migrate(&args),
        ConfigAction::Show(args) => show::handle_show(&args),
        ConfigAction::Schema(args) => schema::handle_schema(&args),
        ConfigAction::Explain(args) => schema::handle_explain(&args),
        ConfigAction::Propose(args) => propose::handle_propose(&args),
    }
}
