//! `egregore config show`: every effective key of the machine config and the project manifest, and where each value
//! comes from.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use egregore_factory_rules::MachineText;
use egregore_factory_rules::archon_checks::{CheckedArchons, CheckedFile};
use egregore_factory_rules::archon_files::ArchonFiles;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::{ArchonConfig, ArchonSource, DaemonConfig};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::migration::ConfigFile;
use egregore_factory_rules::schema::{
    ArchonPool, Field, Setting, Source, archon_fields, archon_pool, checkout_fields, effective, pools,
};
use egregore_factory_rules::text::one_line;

use super::migrate::named_or_checkout_manifest;
use crate::wiring::{daemon_config_path, defaults_path};

#[derive(Args)]
pub(crate) struct ShowArgs {
    /// Dotted key prefix, such as `aeon`, `manifest.review`, or `harnesses.claude`. A prefix without `machine.`,
    /// `project.`, `manifest.`, or `resolved.` matches keys in every namespace. Without it, the command prints every key.
    prefix: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the project manifest (`.agents/egregore.toml` in the checkout that holds the current directory).
    #[arg(long)]
    manifest: Option<PathBuf>,
}

/// One namespace of printed keys and the file its values come from.
struct Section {
    namespace: &'static str,
    path: PathBuf,
    settings: Vec<Setting>,
}

pub(super) fn handle_show(args: &ShowArgs) -> Result<ExitCode> {
    let mut stdout = io::stdout().lock();
    let prefix = args.prefix.as_deref().unwrap_or("");
    let machine_path = daemon_config_path(args.config.as_deref())?;
    let machine = machine_path.as_path();
    let defaults = defaults_path(args.config.as_deref())?;
    let sections = sections(args, machine, &defaults, &mut stdout)?;
    if sections.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    let defaults = defaults.as_path();
    let lines: Vec<(String, String, String)> = sections
        .iter()
        .flat_map(|section| {
            section.settings.iter().filter_map(move |setting| {
                let key = format!("{}.{}", section.namespace, setting.key);
                shown(prefix, section.namespace, &setting.key)
                    .then(|| (key, setting.value.clone(), source(&section.path, defaults, setting.source)))
            })
        })
        .collect();
    if lines.is_empty() {
        writeln!(stdout, "No key starts with {prefix}.")?;
        return Ok(ExitCode::FAILURE);
    }
    let width = lines.iter().map(|(key, value, _)| key.len() + value.len()).max().unwrap_or(0);
    for (key, value, source) in lines {
        let pad = width - key.len() - value.len();
        writeln!(stdout, "{key} = {value}{:pad$}  # {source}", "")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads the machine config and the manifest, and notes on `out` each file the command reads or cannot find. `defaults`
/// is the file whose `[defaults]` the manifest runs over, which in a sandbox is not the machine config.
fn sections(args: &ShowArgs, machine: &Path, defaults: &Path, out: &mut impl Write) -> Result<Vec<Section>> {
    let mut sections = Vec::new();
    let machine_text = read(machine)?;
    let checked = machine_text.as_deref().map(|text| CheckedArchons::read(machine, text));
    match machine_text.as_deref().zip(checked.as_ref()) {
        Some((text, checked)) => {
            writeln!(out, "# machine config: {}", machine.display())?;
            sections.push(Section {
                namespace: "machine",
                path: machine.to_path_buf(),
                settings: effective(ConfigFile::Machine, text)?,
            });
            sections.extend(archon_sections(checked, out)?);
            match &checked.config {
                Ok(config) => sections.extend(resolved_sections(config, machine, text, &checked.machine_files)?),
                Err(err) => writeln!(out, "# resolved pools: none, because the machine config does not load: {err}")?,
            }
        }
        None => writeln!(out, "# machine config: none at {}", machine.display())?,
    }
    let archons = archons_beside(defaults, machine, checked.as_ref());
    let defaults_text = read(defaults)?;
    if defaults != machine && defaults_text.is_some() {
        writeln!(out, "# [defaults]: {}", defaults.display())?;
    }
    match named_or_checkout_manifest(args.manifest.as_deref())? {
        Some(path) => match read(&path)? {
            Some(text) => {
                writeln!(out, "# project manifest: {}", path.display())?;
                let defaults = defaults_text.as_deref().map(|text| MachineText { text, archons: &archons });
                let settings = manifest_settings(&path, &text, defaults, out)?;
                sections.push(Section { namespace: "manifest", settings, path });
            }
            None => writeln!(out, "# project manifest: none at {}", path.display())?,
        },
        None => writeln!(out, "# project manifest: none, since the current directory is in no checkout with one")?,
    }
    Ok(sections)
}

/// Returns the pools of the roles and then of each archon in `config`, the machine config `text` at `machine`.
fn resolved_sections(config: &DaemonConfig, machine: &Path, text: &str, archons: &ArchonFiles) -> Result<Vec<Section>> {
    let resolved = |path: &Path, settings| Section { namespace: "resolved", path: path.to_path_buf(), settings };
    let mut sections = vec![resolved(machine, pools(MachineText { text, archons })?)];
    for archon in &config.archons {
        let ArchonPool { file, settings } = archon_pool(config, archon, text)?;
        sections.push(resolved(file.as_deref().unwrap_or(machine), settings));
    }
    Ok(sections)
}

/// Returns the settings of each archon file that loads, and notes on `out` each file and why another does not load.
fn archon_sections(checked: &CheckedArchons, out: &mut impl Write) -> Result<Vec<Section>> {
    let mut sections = Vec::new();
    for ArchonFile { namespace, path, fields } in archon_files(checked) {
        match fields {
            Ok(fields) => {
                writeln!(out, "# {namespace} archon: {}", path.display())?;
                let settings = fields.into_iter().map(|field| field.setting).collect();
                sections.push(Section { namespace, path, settings });
            }
            Err(reason) => writeln!(out, "# archon not shown: {}", one_line(&reason))?,
        }
    }
    Ok(sections)
}

/// One archon file and its settings as `archons.<name>.<key>`, or why it does not load, which starts with its path.
pub(super) struct ArchonFile {
    /// The namespace its keys print in, which tells a project's archon from one of the machine.
    namespace: &'static str,
    pub(super) path: PathBuf,
    pub(super) fields: std::result::Result<Vec<Field>, String>,
}

pub(super) fn archon_files(checked: &CheckedArchons) -> Vec<ArchonFile> {
    checked
        .files
        .iter()
        .map(|CheckedFile { path, archon }| {
            let fields = match archon {
                Ok(archon) => file_fields(path, archon).map_err(|err| err.to_string()),
                Err(err) => Err(err.to_string()),
            };
            let is_of_project =
                archon.as_ref().is_ok_and(|archon| matches!(archon.source, ArchonSource::ProjectFile { .. }));
            ArchonFile { namespace: if is_of_project { "project" } else { "machine" }, path: path.clone(), fields }
        })
        .collect()
}

fn file_fields(path: &Path, archon: &ArchonConfig) -> Result<Vec<Field>> {
    let text = fs::read_to_string(path)?;
    archon_fields(archon, &text)
}

/// Returns the archon files that load with the `[defaults]` file: those in `checked` when it is the machine config, and
/// none when it is the file the daemon hands a sandboxed agent.
pub(super) fn archons_beside(defaults: &Path, machine: &Path, checked: Option<&CheckedArchons>) -> ArchonFiles {
    match checked {
        Some(checked) if defaults == machine => checked.machine_files.clone(),
        _ => ArchonFiles::none(defaults),
    }
}

/// Returns the manifest's settings, noting on `out` why they show no `[defaults]` when a file does not load.
fn manifest_settings(
    path: &Path,
    text: &str,
    machine: Option<MachineText<'_>>,
    out: &mut impl Write,
) -> Result<Vec<Setting>> {
    let fields = match inherited_fields(path, text, machine) {
        Ok(fields) => fields,
        Err(reason) => {
            let alone = checkout_fields(path, text, None)?;
            writeln!(out, "# [defaults]: not shown, because {reason}")?;
            alone
        }
    };
    Ok(fields.into_iter().map(|field| field.setting).collect())
}

/// Returns the settings of the manifest `text` at `path` over the `[defaults]` of the machine config `machine`, or which of the
/// two does not load.
pub(super) fn inherited_fields(
    path: &Path,
    text: &str,
    machine: Option<MachineText<'_>>,
) -> std::result::Result<Vec<Field>, String> {
    ProjectConfig::parse(text).map_err(|err| format!("the project manifest does not load: {err}"))?;
    checkout_fields(path, text, machine).map_err(|err| format!("the machine config does not load: {err}"))
}

pub(super) fn read(path: &Path) -> Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    fs::read_to_string(path).map(Some).map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))
}

/// Names the namespaces that printed keys start with.
const NAMESPACES: [&str; 4] = ["machine", "project", "manifest", "resolved"];

/// Returns whether the key prints for `prefix`. A prefix without a namespace matches keys in every namespace. A role's
/// pool also prints when the prefix names the role, so `aeon` shows the aeon's model chain beside its
/// `[aeon]` keys.
fn shown(prefix: &str, namespace: &str, key: &str) -> bool {
    if starts_with_segments(&format!("{namespace}.{key}"), prefix) {
        return true;
    }
    if NAMESPACES.iter().any(|name| starts_with_segments(prefix, name)) {
        return false;
    }
    starts_with_segments(key, prefix) || (namespace == "resolved" && names_role(key, prefix))
}

fn names_role(key: &str, prefix: &str) -> bool {
    key.strip_prefix("roles.").is_some_and(|pool| starts_with_segments(pool, prefix))
}

/// Returns whether `prefix` is a whole number of `key`'s dotted segments, so `aeon` matches `aeon.effort`
/// but not `aeon_x`, and `role_slots` matches `role_slots[0].harness`.
fn starts_with_segments(key: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || key == prefix
        || key.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
}

/// Names where a value of the file at `path` comes from, which is the file at `defaults` when inherited.
pub(super) fn source(path: &Path, defaults: &Path, source: Source) -> String {
    match source {
        Source::Line(line) => format!("{}:{line}", from_home(path)),
        Source::Defaults(line) => format!("{}:{line}", from_home(defaults)),
        Source::ReviewWorkflow => "the review workflow in the checkout".to_owned(),
        Source::Default => "default".to_owned(),
    }
}

/// Returns the path with a leading home directory written `~`, which keeps each line short enough to read.
fn from_home(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
