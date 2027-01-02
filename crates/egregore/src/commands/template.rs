//! `egregore template show`: prints a template a person can edit, as the project or the machine has it.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::templates::{TEMPLATES, Template};
use egregore_swarm_runtime::git::{checkout_root, main_checkout_root};

use crate::wiring::{manifest_defaults, template_scope};

#[derive(Subcommand)]
pub(crate) enum TemplateAction {
    /// Print the template in use, with your own placeholders filled in and egregore's as written. Where it came from goes to
    /// stderr.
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
    let config = ProjectConfig::load_layered_or_default(&manifest_root(&repo_path)?, &manifest_defaults(None)?)?;
    let found = template.find(&template_scope(&repo_path, config.forge.kind)?)?;
    writeln!(io::stderr().lock(), "From {}", found.source())?;
    write!(io::stdout().lock(), "{}", found.text())?;
    Ok(ExitCode::SUCCESS)
}

/// Returns the root of the checkout that contains `path`, or of the main checkout when the manifest is untracked and
/// only that one holds it.
fn manifest_root(path: &Path) -> Result<PathBuf> {
    let root = checkout_root(path)?;
    if ProjectConfig::manifest_path(&root).is_file() { Ok(root) } else { main_checkout_root(path) }
}

fn named(name: &str) -> Result<Template> {
    Template::named(name).ok_or_else(|| {
        let names = TEMPLATES.map(|template| template.name()).join(", ");
        Error::Validation(format!("no template is called `{name}`. The templates are: {names}"))
    })
}
