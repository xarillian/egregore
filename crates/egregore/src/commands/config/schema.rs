//! `egregore config schema` and `egregore config explain`: what the schema of each configuration file says.

use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::error::Result;
use egregore_factory_rules::migration::ConfigFile;
use egregore_factory_rules::schema::{KeyDoc, explain, pretty};

#[derive(Args)]
pub(crate) struct SchemaArgs {
    /// The file whose schema to print.
    #[arg(value_enum)]
    file: SchemaFile,
}

#[derive(Clone, Copy, ValueEnum)]
enum SchemaFile {
    /// The machine config, `~/.config/egregore/config.toml`.
    Machine,
    /// The project manifest, `.agents/egregore.toml`.
    Manifest,
}

impl From<SchemaFile> for ConfigFile {
    fn from(file: SchemaFile) -> Self {
        match file {
            SchemaFile::Machine => Self::Machine,
            SchemaFile::Manifest => Self::Manifest,
        }
    }
}

#[derive(Args)]
pub(crate) struct ExplainArgs {
    /// The key, as dotted TOML: `aeon.watch_minutes`, `review.passes`, or `projects."owner/repo".path`.
    key: String,
}

pub(super) fn handle_schema(args: &SchemaArgs) -> Result<ExitCode> {
    io::stdout().lock().write_all(pretty(args.file.into())?.as_bytes())?;
    Ok(ExitCode::SUCCESS)
}

/// Explains the key, and the keys under it, from each file that has it, since a key such as `agents.spec.skills`
/// lives in both.
pub(super) fn handle_explain(args: &ExplainArgs) -> Result<ExitCode> {
    let mut stdout = io::stdout().lock();
    let found: Vec<(ConfigFile, KeyDoc)> = [ConfigFile::Machine, ConfigFile::Manifest]
        .into_iter()
        .flat_map(|file| explain(file, &args.key).into_iter().map(move |doc| (file, doc)))
        .collect();
    if found.is_empty() {
        writeln!(stdout, "Neither the machine config nor the project manifest has a key {}.", args.key)?;
        return Ok(ExitCode::FAILURE);
    }
    for (index, (file, doc)) in found.iter().enumerate() {
        if index > 0 {
            writeln!(stdout)?;
        }
        describe(&mut stdout, *file, doc)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn describe(out: &mut impl Write, file: ConfigFile, doc: &KeyDoc) -> Result<()> {
    let place = match file {
        ConfigFile::Machine => "machine config",
        ConfigFile::Manifest => "project manifest",
    };
    writeln!(out, "{} ({place}, {})", doc.key, doc.kind)?;
    if let Some(description) = &doc.description {
        writeln!(out, "  {description}")?;
    }
    if let Some(default) = &doc.default {
        writeln!(out, "  Default: {default}")?;
    }
    if !doc.allowed.is_empty() {
        writeln!(out, "  Allowed:")?;
    }
    for (value, description) in &doc.allowed {
        match description {
            Some(description) => writeln!(out, "    {value}: {description}")?,
            None => writeln!(out, "    {value}")?,
        }
    }
    Ok(())
}
