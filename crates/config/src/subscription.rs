//! Tells a subscriber when the configuration that applies to a folder changes, whoever changed it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use ::notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::config::ProjectConfig;
use crate::error::{Error, Result};
use crate::resolved::{ResolvedConfig, main_checkout};

/// How long one save's events are collected, since an editor writes, renames, and sets permissions in turn.
const SETTLE: Duration = Duration::from_millis(150);

/// The configuration in force, or why it does not load.
pub type Current = std::result::Result<ResolvedConfig, String>;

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
    let mut watch = Watch {
        folder: folder.to_path_buf(),
        machine_path: machine_path.to_path_buf(),
        watcher,
        watched: BTreeSet::new(),
    };
    watch.follow_files()?;
    thread::Builder::new().name("config".to_owned()).spawn(move || watch.run(&received, on_change))?;
    Ok(Subscription { signals })
}

struct Watch {
    folder: PathBuf,
    machine_path: PathBuf,
    watcher: RecommendedWatcher,
    watched: BTreeSet<PathBuf>,
}

impl Watch {
    fn run(mut self, signals: &Receiver<Signal>, mut on_change: impl FnMut(Current)) {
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

    /// Moves the watch to where the files are now, then reads them, so a change during the move is not missed.
    fn current(&mut self) -> Current {
        self.follow_files()
            .and_then(|()| ResolvedConfig::resolve(&self.folder, &self.machine_path))
            .map_err(|err| err.to_string())
    }

    /// Watches the directories that hold the files. A rename over a file ends a watch on the file itself.
    fn follow_files(&mut self) -> Result<()> {
        let manifest = main_checkout(&self.folder)?.map(|root| ProjectConfig::manifest_path(&root));
        let wanted: BTreeSet<PathBuf> = [Some(self.machine_path.clone()), manifest]
            .into_iter()
            .flatten()
            .flat_map(|file| directories(&file))
            .collect();
        for gone in self.watched.difference(&wanted) {
            // The system already ended the watch on a directory that was deleted.
            drop(self.watcher.unwatch(gone));
        }
        self.watched.retain(|dir| wanted.contains(dir));
        for dir in wanted {
            if !self.watched.contains(&dir) {
                self.watcher.watch(&dir, RecursiveMode::NonRecursive).map_err(|err| cannot_watch(&err))?;
                self.watched.insert(dir);
            }
        }
        Ok(())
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
