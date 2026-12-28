//! `egregore config show`: every effective key of the machine config and the project manifest, and where each value
//! comes from.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::migration::ConfigFile;
use egregore_factory_rules::schema::{Field, Setting, Source, effective, fields, layered_fields, pools};

use super::migrate::checkout_manifest;
use crate::wiring::daemon_config_path;

#[derive(Args)]
pub(crate) struct ShowArgs {
    /// Dotted key prefix, such as `aeon`, `manifest.review`, or `harnesses.claude`. A prefix without `machine.`,
    /// `manifest.`, or `resolved.` matches keys in every namespace. Without it, the command prints every key.
    prefix: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the project manifest (`.agents/egregore.toml` in the checkout that holds the current directory).
    #[arg(long)]
    manifest: Option<PathBuf>,
}

/// Returns the manifest `text`'s settings over the `[defaults]` of the machine config `machine`, when there is one.
pub(super) fn manifest_fields(text: &str, machine: Option<&str>) -> Result<Vec<Field>> {
    match machine {
        Some(machine) => layered_fields(text, machine),
        None => fields(ConfigFile::Manifest, text),
    }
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
    let sections = sections(args, machine, &mut stdout)?;
    if sections.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    let lines: Vec<(String, String, String)> = sections
        .iter()
        .flat_map(|section| {
            section.settings.iter().filter_map(move |setting| {
                let key = format!("{}.{}", section.namespace, setting.key);
                shown(prefix, section.namespace, &setting.key)
                    .then(|| (key, setting.value.clone(), source(&section.path, machine, setting.source)))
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

/// Reads the machine config and the manifest, and notes on `out` each file the command reads or cannot find.
fn sections(args: &ShowArgs, machine: &Path, out: &mut impl Write) -> Result<Vec<Section>> {
    let mut sections = Vec::new();
    let machine_text = read(machine)?;
    match &machine_text {
        Some(text) => {
            writeln!(out, "# machine config: {}", machine.display())?;
            sections.push(Section {
                namespace: "machine",
                path: machine.to_path_buf(),
                settings: effective(ConfigFile::Machine, text)?,
            });
            match pools(text) {
                Ok(settings) => {
                    sections.push(Section { namespace: "resolved", path: machine.to_path_buf(), settings });
                }
                Err(err) => writeln!(out, "# resolved pools: none, because the machine config does not load: {err}")?,
            }
        }
        None => writeln!(out, "# machine config: none at {}", machine.display())?,
    }
    let manifest = match &args.manifest {
        Some(path) => Some(path.clone()),
        None => checkout_manifest()?,
    };
    match manifest {
        Some(path) => match read(&path)? {
            Some(text) => {
                writeln!(out, "# project manifest: {}", path.display())?;
                let settings = manifest_settings(&text, machine_text.as_deref(), out)?;
                sections.push(Section { namespace: "manifest", settings, path });
            }
            None => writeln!(out, "# project manifest: none at {}", path.display())?,
        },
        None => writeln!(out, "# project manifest: none, since the current directory is in no checkout with one")?,
    }
    Ok(sections)
}

/// Returns the manifest's settings, noting on `out` why they show no `[defaults]` when the machine config does not
/// load.
fn manifest_settings(text: &str, machine: Option<&str>, out: &mut impl Write) -> Result<Vec<Setting>> {
    let fields = match manifest_fields(text, machine) {
        Ok(fields) => fields,
        Err(err) => {
            writeln!(out, "# [defaults]: not shown, because the machine config does not load: {err}")?;
            manifest_fields(text, None)?
        }
    };
    Ok(fields.into_iter().map(|field| field.setting).collect())
}

pub(super) fn read(path: &Path) -> Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    fs::read_to_string(path).map(Some).map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))
}

/// Names the namespaces that printed keys start with.
const NAMESPACES: [&str; 3] = ["machine", "manifest", "resolved"];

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
    Role::ALL.iter().any(|role| {
        prefix == role.as_str() && (key == format!("roles.{role}") || key.starts_with(&format!("roles.{role}[")))
    })
}

/// Returns whether `prefix` is a whole number of `key`'s dotted segments, so `aeon` matches `aeon.effort`
/// but not `aeon_x`, and `role_slots` matches `role_slots[0].harness`.
fn starts_with_segments(key: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || key == prefix
        || key.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
}

/// Names where a value of the file at `path` comes from, which is the machine config at `machine` when inherited.
pub(super) fn source(path: &Path, machine: &Path, source: Source) -> String {
    match source {
        Source::Line(line) => format!("{}:{line}", from_home(path)),
        Source::Defaults(line) => format!("{}:{line}", from_home(machine)),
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
