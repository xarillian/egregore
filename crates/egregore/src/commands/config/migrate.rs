//! `egregore config migrate`: rewrites configuration files that still use removed or reshaped keys.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use egregore_contracts::files::stage_through_links;
use egregore_factory_rules::archon_files::ArchonFiles;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::migration::{
    ConfigFile, ConfigText, Migration, MissingManifest, listed_project_paths, migrate,
};
use egregore_swarm_runtime::git::checkout_root;

use crate::wiring::daemon_config_path;

#[derive(Args)]
pub(crate) struct MigrateArgs {
    /// Write the rewritten files. Without it, the command prints the changes and writes nothing.
    #[arg(long)]
    write: bool,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the project manifest (`.agents/egregore.toml` in the checkout that holds the current directory).
    #[arg(long)]
    manifest: Option<PathBuf>,
}

/// Migrates the files together, since manifest entries may move into the machine config, so a file that cannot migrate
/// keeps every file from it.
pub(super) fn handle_migrate(args: &MigrateArgs) -> Result<ExitCode> {
    let mut stdout = io::stdout().lock();
    let Targets { files, missing } = files_to_migrate(args)?;
    let machine = files.iter().find(|(file, _)| *file == ConfigFile::Machine);
    let archons = match machine {
        Some((_, path)) => ArchonFiles::beside(path)?,
        None => ArchonFiles::none(&daemon_config_path(args.config.as_deref())?),
    };
    let texts = files.iter().map(|(_, path)| read(path)).collect::<Result<Vec<String>>>()?;
    let names: Vec<String> = files.iter().map(|(_, path)| path.display().to_string()).collect();
    let configs: Vec<ConfigText<'_>> = files
        .iter()
        .zip(&texts)
        .zip(&names)
        .map(|(((file, _), text), name)| ConfigText { file: *file, name, text })
        .collect();
    let migrations = match migrate(&configs, &missing, &archons) {
        Ok(migrations) => migrations,
        Err(err) => {
            writeln!(stdout, "Cannot migrate: {err}\nNothing was written.")?;
            return Ok(ExitCode::FAILURE);
        }
    };
    for ((_, path), migration) in files.iter().zip(&migrations) {
        report(&mut stdout, path, migration)?;
    }
    if args.write {
        write_all(&mut stdout, &files, &migrations)?;
    } else {
        writeln!(stdout, "Nothing was written. Run `egregore config migrate --write` to apply these changes.")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes each changed file. Every file is staged beside its target before any replaces its target, so a file that
/// cannot be written leaves every file as it was, since values move between them. The manifests replace theirs before
/// the machine config, so a failed rename leaves a moved setting in the machine config, where the next run moves it
/// again.
fn write_all(out: &mut impl Write, files: &[(ConfigFile, PathBuf)], migrations: &[Migration]) -> Result<()> {
    let changed = || files.iter().zip(migrations).filter(|(_, migration)| !migration.changes.is_empty());
    let manifests = changed().filter(|((file, _), _)| *file == ConfigFile::Manifest);
    let machine = changed().filter(|((file, _), _)| *file == ConfigFile::Machine);
    let staged = manifests
        .chain(machine)
        .map(|((_, path), migration)| Ok((path, stage_through_links(path, &migration.text)?)))
        .collect::<Result<Vec<_>>>()?;
    for (path, file) in staged {
        file.replace()?;
        writeln!(out, "Wrote {}.", path.display())?;
    }
    Ok(())
}

/// The files to migrate, and the projects the machine config lists whose manifest is not on disk.
struct Targets {
    files: Vec<(ConfigFile, PathBuf)>,
    missing: Vec<MissingManifest>,
}

/// Returns the machine config, the project manifest named on the command line or found in the current checkout, and
/// the manifest of each project the machine config lists, each once. Every listed project gets its manifest migrated,
/// since review and CI repair settings move from the machine config into each one.
fn files_to_migrate(args: &MigrateArgs) -> Result<Targets> {
    let machine = match &args.config {
        Some(path) => Some(path.clone()),
        None => Some(DaemonConfig::default_path()?).filter(|path| path.is_file()),
    };
    let manifest = match &args.manifest {
        Some(path) => Some(path.clone()),
        None => checkout_manifest()?,
    };
    let (listed, missing) = match &machine {
        Some(path) => listed_manifests(&read(path)?),
        None => (Vec::new(), Vec::new()),
    };
    let mut seen = Vec::new();
    let files: Vec<(ConfigFile, PathBuf)> = [(ConfigFile::Machine, machine), (ConfigFile::Manifest, manifest)]
        .into_iter()
        .filter_map(|(file, path)| path.map(|path| (file, path)))
        .chain(listed.into_iter().map(|path| (ConfigFile::Manifest, path)))
        .filter(|(_, path)| {
            let real = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let new = !seen.contains(&real);
            seen.push(real);
            new
        })
        .collect();
    if files.is_empty() {
        return Err(Error::Config(
            "found no machine config or project manifest to migrate: pass --config or --manifest".to_owned(),
        ));
    }
    Ok(Targets { files, missing })
}

/// Splits the projects a machine config lists into the manifests on disk and the projects without one.
fn listed_manifests(machine_text: &str) -> (Vec<PathBuf>, Vec<MissingManifest>) {
    let (found, missing): (Vec<_>, Vec<_>) = listed_project_paths(machine_text)
        .into_iter()
        .map(|project| (ProjectConfig::manifest_path(&project), project))
        .partition(|(manifest, _)| manifest.is_file());
    let missing = missing.into_iter().map(|(manifest, project)| MissingManifest { project, manifest }).collect();
    (found.into_iter().map(|(manifest, _)| manifest).collect(), missing)
}

/// Returns `named`, whether or not a file is there, or else the current checkout's manifest when it has one.
pub(super) fn named_or_checkout_manifest(named: Option<&Path>) -> Result<Option<PathBuf>> {
    named.map_or_else(checkout_manifest, |path| Ok(Some(path.to_path_buf())))
}

/// Returns the current checkout's `.agents/egregore.toml`, or `None` outside a checkout or when it has none.
fn checkout_manifest() -> Result<Option<PathBuf>> {
    let Ok(root) = checkout_root(&std::env::current_dir()?) else {
        return Ok(None);
    };
    Ok(Some(ProjectConfig::manifest_path(&root)).filter(|path| path.is_file()))
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))
}

fn report(out: &mut impl Write, path: &Path, migration: &Migration) -> Result<()> {
    writeln!(out, "{}", path.display())?;
    if migration.changes.is_empty() {
        writeln!(out, "  Nothing to migrate.")?;
    }
    for change in &migration.changes {
        writeln!(out, "  {change}")?;
    }
    Ok(())
}
