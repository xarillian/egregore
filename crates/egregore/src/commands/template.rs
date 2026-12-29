//! `egregore template show`: prints a template a person can edit, as the project or the machine has it.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::templates::{PULL_REQUEST, TEMPLATES, Template, machine_templates_dir};
use egregore_swarm_runtime::git::main_checkout_root;

use crate::wiring::manifest_defaults;

#[derive(Subcommand)]
pub(crate) enum TemplateAction {
    /// Print the template in use, with its placeholders unfilled. Where it came from goes to stderr.
    Show {
        /// `pull-request`, `snag`, or `comment-signature`.
        name: String,
        /// Checkout of the project whose template to print.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
}

pub(crate) fn handle_template(action: TemplateAction) -> Result<ExitCode> {
    let TemplateAction::Show { name, repo_path } = action;
    let template = named(&name)?;
    let config = ProjectConfig::load_layered_or_default(&repo_path, &manifest_defaults(None)?)?;
    let checkout = if template == PULL_REQUEST { repo_path } else { main_checkout_root(&repo_path)? };
    let found = template.find(&checkout, config.forge.kind, Some(&machine_templates_dir()?))?;
    writeln!(io::stderr().lock(), "From {}", found.source())?;
    write!(io::stdout().lock(), "{}", found.text())?;
    Ok(ExitCode::SUCCESS)
}

fn named(name: &str) -> Result<Template> {
    Template::named(name).ok_or_else(|| {
        let names = TEMPLATES.map(|template| template.name()).join(", ");
        Error::Validation(format!("no template is called `{name}`. The templates are: {names}"))
    })
}
