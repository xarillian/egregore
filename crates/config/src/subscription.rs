//! Tells a subscriber when configuration files change, whoever changed them.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use ::notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::archon_files::{archon_paths, archons_dir};
use crate::config::ProjectConfig;
use crate::error::{Error, Result};
use crate::places::{LISTS, Listing, MachineFiles, Place, Texts, listed_projects, places};
use crate::project_archons::PROJECT_ARCHONS_DIR;
use crate::resolved::{ResolvedConfig, main_checkout};
use crate::rules::RuleKind;

/// How long one save's events are collected, since an editor writes, renames, and sets permissions in turn.
const SETTLE: Duration = Duration::from_millis(150);

/// The configuration in force, or why it does not load.
pub type Current = std::result::Result<ResolvedConfig, String>;

/// Every place that holds settings, or why they cannot be read.
pub type CurrentPlaces = std::result::Result<Vec<Place>, String>;

enum Signal {
    Changed,
    Unsubscribed,
}

/// Calls its subscriber until it is dropped.
#[derive(Debug)]
pub struct Subscription {
    signals: Sender<Signal>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // The thread is gone when the send fails, which is what the drop asks for.
        drop(self.signals.send(Signal::Unsubscribed));
    }
}

/// Calls `on_change` on a thread of its own with the configuration of `folder`, once at the start and again after
/// each change to the machine config at `machine_path` or to the project's manifest. Saves that change no value make
/// no call.
///
/// # Errors
///
/// Returns [`Error::Io`] when the system cannot watch files or start the thread.
pub fn subscribe(
    folder: &Path,
    machine_path: &Path,
    on_change: impl FnMut(Current) + Send + 'static,
) -> Result<Subscription> {
    let (folder, machine_path) = (folder.to_path_buf(), machine_path.to_path_buf());
    let files = resolved_files(&folder, &machine_path)?;
    let read = move || Reading {
        value: ResolvedConfig::resolve(&folder, &machine_path).map_err(|err| err.to_string()),
        files: resolved_files(&folder, &machine_path),
    };
    start(&files, read, on_change)
}

/// Calls `on_change` on a thread of its own with every place of `machine`, once at the start and again after a change to
/// one of their files. A new instruction file in a folder that held none makes no call.
///
/// # Errors
///
/// Returns [`Error::Io`] when the system cannot watch files or start the thread.
pub fn subscribe_to_places(
    machine: MachineFiles,
    on_change: impl FnMut(CurrentPlaces) + Send + 'static,
) -> Result<Subscription> {
    let files = [machine.config.clone()];
    let read = move || {
        let value = places(&machine, &Texts::default(), Listing::Fresh);
        let files = Ok(place_files(&machine, value.as_deref().unwrap_or(&[])));
        Reading { value: value.map_err(|err| err.to_string()), files }
    };
    start(&files, read, on_change)
}

fn resolved_files(folder: &Path, machine_path: &Path) -> Result<Vec<PathBuf>> {
    let manifest = main_checkout(folder)?.map(|root| ProjectConfig::manifest_path(&root));
    let machine = [machine_path.to_path_buf()].into_iter().chain(archon_files(machine_path));
    Ok(machine.chain(manifest).collect())
}

/// Stands for any file of a folder, since a watch is on the folder.
const ANY: &str = "any";

/// Returns the archon files beside the machine config at `machine_path`, and any other file of their folder.
fn archon_files(machine_path: &Path) -> Vec<PathBuf> {
    let dir = archons_dir(machine_path);
    // A folder that cannot be read keeps its watch, and reading the config reports the failure.
    let files = archon_paths(&dir).unwrap_or_else(|_| Vec::new());
    files.into_iter().chain([dir.join(ANY)]).collect()
}

/// Returns the files that `places` come from, and a file in each folder that they list.
fn place_files(machine: &MachineFiles, places: &[Place]) -> Vec<PathBuf> {
    let text = Texts::default().read(&machine.config).ok().flatten().unwrap_or_default();
    let of_project = |root: PathBuf| {
        let archons = [Path::new(PROJECT_ARCHONS_DIR)];
        let folders = RuleKind::ALL.iter().map(|kind| Path::new(kind.dir())).chain(archons);
        let folders = folders.map(|folder| root.join(folder).join(ANY)).collect::<Vec<_>>();
        let lists = LISTS.map(|list| root.join(list));
        [ProjectConfig::manifest_path(&root)].into_iter().chain(folders).chain(lists).collect::<Vec<_>>()
    };
    let documents = places.iter().flat_map(|place| &place.documents).map(|document| document.path.clone());
    let templates = places.iter().flat_map(|place| &place.templates).map(|template| template.path.clone());
    let issue_templates = places.iter().filter_map(|place| place.issue_templates.as_ref());
    let issue_templates = issue_templates.map(|templates| templates.folder.join(ANY));
    let placeholders = places.iter().map(|place| place.placeholders.path.clone());
    let projects = listed_projects(&text).into_iter().flat_map(|(_, root)| of_project(root));
    let archons = archon_files(&machine.config);
    let prompts = places.iter().flat_map(|place| &place.archons).map(|archon| archon.prompt.path.clone());
    // An archon can name any path, and one that cannot be watched must not keep the places from being read.
    let prompts = prompts.filter(|prompt| directories(prompt).iter().all(|dir| fs::read_dir(dir).is_ok()));
    let of_machine = [machine.config.clone()].into_iter().chain(archons);
    of_machine
        .chain(projects)
        .chain(documents)
        .chain(templates)
        .chain(issue_templates)
        .chain(placeholders)
        .chain(prompts)
        .collect()
}

/// What a subscriber gets, and the files it comes from.
struct Reading<T> {
    value: std::result::Result<T, String>,
    files: Result<Vec<PathBuf>>,
}

/// Watches `files` and calls `on_change` with each new value that `read` returns. The watch moves to the files that
/// `read` names.
fn start<T: Clone + PartialEq + 'static>(
    files: &[PathBuf],
    read: impl FnMut() -> Reading<T> + Send + 'static,
    on_change: impl FnMut(std::result::Result<T, String>) + Send + 'static,
) -> Result<Subscription> {
    let (signals, received) = channel();
    let events = signals.clone();
    let watcher = ::notify::recommended_watcher(move |event: ::notify::Result<::notify::Event>| {
        // Reading a file is an event too, and following it would read the file again without end.
        if event.map_or(true, |event| !event.kind.is_access()) {
            // The subscriber is gone when the send fails.
            drop(events.send(Signal::Changed));
        }
    })
    .map_err(|err| cannot_watch(&err))?;
    let mut watch = Watch { read, watcher, watched: BTreeSet::new() };
    watch.follow(files)?;
    thread::Builder::new().name("config".to_owned()).spawn(move || watch.run(&received, on_change))?;
    Ok(Subscription { signals })
}

struct Watch<R> {
    read: R,
    watcher: RecommendedWatcher,
    watched: BTreeSet<PathBuf>,
}

/// Whether the watch covers a directory that it did not cover before.
#[derive(PartialEq, Eq)]
enum Coverage {
    Same,
    Wider,
}

impl<R> Watch<R> {
    fn run<T: Clone + PartialEq>(
        mut self,
        signals: &Receiver<Signal>,
        mut on_change: impl FnMut(std::result::Result<T, String>),
    ) where
        R: FnMut() -> Reading<T>,
    {
        let mut last = self.current();
        on_change(last.clone());
        while let Ok(Signal::Changed) = signals.recv() {
            thread::sleep(SETTLE);
            if signals.try_iter().any(|signal| matches!(signal, Signal::Unsubscribed)) {
                return;
            }
            let now = self.current();
            if now != last {
                on_change(now.clone());
                last = now;
            }
        }
    }

    /// Reads the value, and reads it again whenever the watch had to widen for it, so a change before that is not
    /// missed.
    fn current<T>(&mut self) -> std::result::Result<T, String>
    where
        R: FnMut() -> Reading<T>,
    {
        loop {
            let Reading { value, files } = (self.read)();
            match files.and_then(|files| self.follow(&files)) {
                Ok(Coverage::Same) => return value,
                Ok(Coverage::Wider) => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    }

    /// Watches the directories that hold `files`, and no others. A rename over a file ends a watch on the file itself.
    fn follow(&mut self, files: &[PathBuf]) -> Result<Coverage> {
        let wanted: BTreeSet<PathBuf> = files.iter().flat_map(|file| directories(file)).collect();
        for gone in self.watched.difference(&wanted) {
            // The system already ended the watch on a directory that was deleted.
            drop(self.watcher.unwatch(gone));
        }
        self.watched.retain(|dir| wanted.contains(dir));
        let mut coverage = Coverage::Same;
        for dir in wanted {
            if !self.watched.contains(&dir) {
                self.watcher.watch(&dir, RecursiveMode::NonRecursive).map_err(|err| cannot_watch(&err))?;
                self.watched.insert(dir);
                coverage = Coverage::Wider;
            }
        }
        Ok(coverage)
    }
}

/// Returns the directory that holds `file`, and the one that holds the file a symlink there names. A directory that
/// does not exist yet is replaced by the nearest one above it that does.
fn directories(file: &Path) -> Vec<PathBuf> {
    let nearest = |path: &Path| path.ancestors().skip(1).find(|dir| dir.is_dir()).map(Path::to_path_buf);
    let target = fs::canonicalize(file).ok().and_then(|target| nearest(&target));
    [nearest(file), target].into_iter().flatten().collect()
}

fn cannot_watch(err: &::notify::Error) -> Error {
    Error::Io(std::io::Error::other(format!("cannot watch the config files: {err}")))
}

#[cfg(test)]
mod tests;
