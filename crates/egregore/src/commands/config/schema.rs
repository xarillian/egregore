//! `egregore config schema` and `egregore config explain`: what the schema of each configuration file says.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::MachineText;
use egregore_factory_rules::archon_checks::CheckedArchons;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::migration::ConfigFile;
use egregore_factory_rules::schema::{Field, KeyDoc, explain, fields, names, pretty};

use super::migrate::named_or_checkout_manifest;
use super::show::{ArchonFile, archon_files, archons_beside, inherited_fields, read, source};
use crate::wiring::{daemon_config_path, defaults_path};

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
    /// The file of one archon, `~/.config/egregore/archons/<name>.toml` or `.agents/archons/<name>.toml`.
    Archon,
}

impl From<SchemaFile> for ConfigFile {
    fn from(file: SchemaFile) -> Self {
        match file {
            SchemaFile::Machine => Self::Machine,
            SchemaFile::Manifest => Self::Manifest,
            SchemaFile::Archon => Self::Archon,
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
        if doc.is_leaf(found.iter().filter(|(other, _)| other == file).map(|(_, key)| key)) {
            values.print(&mut stdout, *file, &doc.key, &args.key)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The settings of one file and its path, or why it holds no value to print.
type FileValues = std::result::Result<(PathBuf, Vec<Field>), String>;

/// What the configuration files hold now.
struct InForce {
    defaults_path: PathBuf,
    machine: FileValues,
    /// The archon files, whose keys the schema of the machine config documents under `archons.<name>`.
    archons: Vec<ArchonFile>,
    manifest: FileValues,
}

impl InForce {
    fn read(args: &ExplainArgs) -> Result<Self> {
        let machine_path = daemon_config_path(args.config.as_deref())?;
        let machine_text = read(&machine_path)?;
        let checked = machine_text.as_deref().map(|text| CheckedArchons::read(&machine_path, text));
        let machine = match machine_text.as_deref().zip(checked.as_ref()) {
            Some((text, CheckedArchons { config: Ok(_), .. })) => {
                Ok((machine_path.clone(), fields(ConfigFile::Machine, text)?))
            }
            Some((_, CheckedArchons { config: Err(err), .. })) => {
                Err(format!("the machine config does not load: {err}"))
            }
            None => Err(format!("there is no machine config at {}", machine_path.display())),
        };
        let defaults_path = defaults_path(args.config.as_deref())?;
        let archons = archons_beside(&defaults_path, &machine_path, checked.as_ref());
        let defaults_text = read(&defaults_path)?;
        let defaults = defaults_text.as_deref().map(|text| MachineText { text, archons: &archons });
        let manifest = manifest_values(args, defaults)?;
        let archons = checked.map_or_else(Vec::new, |checked| archon_files(&checked));
        Ok(Self { defaults_path, machine, archons, manifest })
    }

    /// Prints each value of `file` that `documented`, a key of its schema, holds and `wanted` names.
    fn print(&self, out: &mut impl Write, file: ConfigFile, documented: &str, wanted: &str) -> Result<()> {
        let (values, archons) = match file {
            ConfigFile::Machine => (&self.machine, &self.archons[..]),
            ConfigFile::Manifest | ConfigFile::Archon => (&self.manifest, &[][..]),
        };
        let (path, fields) = match values {
            Ok(values) => values,
            Err(reason) => return Ok(writeln!(out, "  No value, because {reason}.")?),
        };
        let of_archons = archons.iter().filter_map(|archon| Some((&archon.path, archon.fields.as_ref().ok()?)));
        let mut matching = std::iter::once((path, fields))
            .chain(of_archons)
            .flat_map(|(path, fields)| fields.iter().map(move |field| (path, field)))
            .filter(|(_, field)| field.doc.key == documented && names(wanted, &field.setting.key))
            .peekable();
        if matching.peek().is_none() {
            writeln!(out, "  No value: the file does not set it, and it has no default.")?;
        }
        for (path, Field { setting, .. }) in matching {
            let from = source(path, &self.defaults_path, setting.source);
            writeln!(out, "  In force: {} = {}  # {from}", setting.key, setting.value)?;
        }
        if documented.starts_with("archons.") {
            for reason in archons.iter().filter_map(|archon| archon.fields.as_ref().err()) {
                writeln!(out, "  Not read: {reason}")?;
            }
        }
        Ok(())
    }
}

/// Reads the manifest `args` names, or the current checkout's, over the `[defaults]` of the machine config `machine`.
fn manifest_values(args: &ExplainArgs, machine: Option<MachineText<'_>>) -> Result<FileValues> {
    let Some(path) = named_or_checkout_manifest(args.manifest.as_deref())? else {
        return Ok(Err("the current directory is in no checkout with a project manifest".to_owned()));
    };
    let Some(text) = read(&path)? else {
        return Ok(Err(format!("there is no project manifest at {}", path.display())));
    };
    Ok(inherited_fields(&path, &text, machine).map(|fields| (path, fields)))
}

fn describe(out: &mut impl Write, file: ConfigFile, doc: &KeyDoc) -> Result<()> {
    let place = match file {
        ConfigFile::Machine => "machine config",
        ConfigFile::Manifest => "project manifest",
        ConfigFile::Archon => "archon file",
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
