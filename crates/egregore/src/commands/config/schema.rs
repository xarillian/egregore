//! `egregore config schema` and `egregore config explain`: what the schema of each configuration file says.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::migration::ConfigFile;
use egregore_factory_rules::schema::{Field, KeyDoc, explain, fields, names, pretty};

use super::migrate::checkout_manifest;
use super::show::{manifest_fields, read, source};
use crate::wiring::daemon_config_path;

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
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the project manifest (`.agents/egregore.toml` in the checkout that holds the current directory).
    #[arg(long)]
    manifest: Option<PathBuf>,
}

pub(super) fn handle_schema(args: &SchemaArgs) -> Result<ExitCode> {
    io::stdout().lock().write_all(pretty(args.file.into())?.as_bytes())?;
    Ok(ExitCode::SUCCESS)
}

/// Explains the key, and the keys under it, from each file that has it, since a key such as `agents.spec.skills`
/// lives in both, and prints what each holds now.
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
    let values = InForce::read(args)?;
    for (index, (file, doc)) in found.iter().enumerate() {
        if index > 0 {
            writeln!(stdout)?;
        }
        describe(&mut stdout, *file, doc)?;
        let under = [format!("{}.", doc.key), format!("{}[].", doc.key)];
        let holds_keys = found.iter().any(|(other, key)| other == file && under.iter().any(|p| key.key.starts_with(p)));
        if !holds_keys {
            values.print(&mut stdout, *file, &doc.key, &args.key)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The settings of one file and its path, or why it holds no value to print.
type FileValues = std::result::Result<(PathBuf, Vec<Field>), String>;

/// What the machine config and the project manifest hold now.
struct InForce {
    machine_path: PathBuf,
    machine: FileValues,
    manifest: FileValues,
}

impl InForce {
    fn read(args: &ExplainArgs) -> Result<Self> {
        let machine_path = daemon_config_path(args.config.as_deref())?;
        let text = read(&machine_path)?;
        let broken = text.as_deref().and_then(|text| DaemonConfig::parse(text).err());
        let broken = broken.map(|err| format!("the machine config does not load: {err}"));
        let machine = match (&text, &broken) {
            (_, Some(reason)) => Err(reason.clone()),
            (Some(text), None) => Ok((machine_path.clone(), fields(ConfigFile::Machine, text)?)),
            (None, None) => Err(format!("there is no machine config at {}", machine_path.display())),
        };
        let manifest = match broken {
            Some(reason) => Err(reason),
            None => manifest_values(args, text.as_deref())?,
        };
        Ok(Self { machine_path, machine, manifest })
    }

    /// Prints each value of `file` that `documented`, a key of its schema, holds and `wanted` names.
    fn print(&self, out: &mut impl Write, file: ConfigFile, documented: &str, wanted: &str) -> Result<()> {
        let values = match file {
            ConfigFile::Machine => &self.machine,
            ConfigFile::Manifest => &self.manifest,
        };
        let (path, fields) = match values {
            Ok(values) => values,
            Err(reason) => return Ok(writeln!(out, "  No value, because {reason}.")?),
        };
        let mut matching =
            fields.iter().filter(|field| field.doc.key == documented && names(wanted, &field.setting.key)).peekable();
        if matching.peek().is_none() {
            writeln!(out, "  No value: the file does not set it, and it has no default.")?;
        }
        for Field { setting, .. } in matching {
            let from = source(path, &self.machine_path, setting.source);
            writeln!(out, "  In force: {} = {}  # {from}", setting.key, setting.value)?;
        }
        Ok(())
    }
}

/// Reads the manifest `args` names, or the current checkout's, over the `[defaults]` of the machine config `machine`.
fn manifest_values(args: &ExplainArgs, machine: Option<&str>) -> Result<FileValues> {
    let path = match &args.manifest {
        Some(path) => Some(path.clone()),
        None => checkout_manifest()?,
    };
    let Some(path) = path else {
        return Ok(Err("the current directory is in no checkout with a project manifest".to_owned()));
    };
    let Some(text) = read(&path)? else {
        return Ok(Err(format!("there is no project manifest at {}", path.display())));
    };
    if let Err(err) = ProjectConfig::parse(&text) {
        return Ok(Err(format!("the project manifest does not load: {err}")));
    }
    Ok(Ok((path, manifest_fields(&text, machine)?)))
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
