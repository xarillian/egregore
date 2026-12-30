//! The egregore config that applies to a space, read again after each change to its files.
use crate::{
    model::SpaceKind,
    mods::{self, Request},
};
use egregore_config::{
    machine::DaemonConfig,
    migration::ConfigFile,
    resolved::ResolvedConfig,
    schema::Source,
    settings::SettingsFile,
    subscription::{Subscription, subscribe},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
};

/// The manifest of a folder's project and the machine config, without the ones that are absent, or why one does not
/// load.
pub type Files = Result<Vec<SettingsFile>, String>;

struct Watched {
    files: Files,
    _subscription: Option<Subscription>,
}

thread_local! {
    /// What mods read, by folder.
    static WATCHED: RefCell<HashMap<PathBuf, Watched>> = RefCell::new(HashMap::new());
}

/// Returns the folder that decides the config of a space on `machine`.
pub fn folder(machine: Option<&str>, folder: &str) -> Result<PathBuf, String> {
    match machine {
        Some(machine) => Err(format!("This space is on {machine}, and its config can only be read there.")),
        None => Ok(folder.into()),
    }
}

/// Returns the kind of a new space that starts in `folder` on this computer.
pub fn kind(folder: &Path) -> SpaceKind {
    match machine_path().and_then(|machine| ResolvedConfig::resolve(folder, &machine).map_err(|e| e.to_string())) {
        Ok(ResolvedConfig { project: Some(_), .. }) => SpaceKind::EgregoreProject,
        Ok(_) => SpaceKind::Plain,
        Err(error) => {
            tracing::warn!("{}: its egregore config does not load: {error}", folder.display());
            SpaceKind::Plain
        }
    }
}

/// Calls `on_change` on another thread with the config of `folder` over the machine config at `machine`, now and after
/// each change.
pub fn watch(
    folder: &Path,
    machine: &Path,
    mut on_change: impl FnMut(Files) + Send + 'static,
) -> Result<Subscription, String> {
    subscribe(folder, machine, move |current| on_change(current.and_then(|resolved| settings(&resolved))))
        .map_err(|e| e.to_string())
}

/// Returns the config of `folder` as mods get it. Later changes arrive as [`Request::ConfigChanged`].
pub fn resolved(folder: &Path) -> Value {
    WATCHED.with_borrow_mut(|watched| {
        let current = watched.entry(folder.to_owned()).or_insert_with(|| start(folder));
        to_json(&current.files)
    })
}

/// Keeps what a changed file now says, and returns whether that differs for a mod.
pub fn store(folder: &Path, files: Files) -> bool {
    WATCHED.with_borrow_mut(|watched| {
        watched.get_mut(folder).is_some_and(|current| {
            let changed = current.files != files;
            current.files = files;
            changed
        })
    })
}

/// Stops watching for every folder that `used` refuses.
pub fn retain(used: impl Fn(&Path) -> bool) {
    WATCHED.with_borrow_mut(|watched| watched.retain(|folder, _| used(folder)));
}

/// Returns `error` in the shape [`resolved`] has.
pub fn unavailable(error: &str) -> Value {
    json!({ "manifest": null, "machine": null, "error": error })
}

fn start(folder: &Path) -> Watched {
    let machine = machine_path();
    let files = machine
        .clone()
        .and_then(|machine| ResolvedConfig::resolve(folder, &machine).map_err(|e| e.to_string()))
        .and_then(|resolved| settings(&resolved));
    let changed = folder.to_owned();
    let on_change = move |files| mods::request(Request::ConfigChanged { folder: changed.clone(), files });
    let subscription = machine
        .and_then(|machine| watch(folder, &machine, on_change))
        .inspect_err(|e| tracing::warn!("{}: {e}", folder.display()))
        .ok();
    Watched { files, _subscription: subscription }
}

pub fn machine_path() -> Result<PathBuf, String> {
    DaemonConfig::default_path().map_err(|e| e.to_string())
}

fn settings(resolved: &ResolvedConfig) -> Files {
    resolved.settings_files().map_err(|e| e.to_string())
}

/// Returns the `sources` entry of a setting that comes from `source`.
fn origin(source: Source) -> Value {
    json!(match source {
        Source::Line(_) => "file",
        Source::Defaults(_) => "defaults",
        // Mods know three sources, and egregore reads the workflow from the checkout itself.
        Source::ReviewWorkflow | Source::Default => "egregore",
    })
}

fn to_json(files: &Files) -> Value {
    let files = match files {
        Ok(files) => files,
        Err(error) => return unavailable(error),
    };
    let of = |file: ConfigFile| {
        files.iter().find(|settings| settings.file == file).map(|settings| {
            let values: serde_json::Map<String, Value> =
                settings.fields.iter().map(|field| (field.setting.key.clone(), field.json())).collect();
            let sources: serde_json::Map<String, Value> =
                settings.fields.iter().map(|field| (field.setting.key.clone(), origin(field.setting.source))).collect();
            json!({ "path": settings.path, "settings": values, "sources": sources })
        })
    };
    json!({ "manifest": of(ConfigFile::Manifest), "machine": of(ConfigFile::Machine), "error": null })
}
