//! Checks the machine config and every archon file as a set of changes leaves them, since they load together.

use std::path::Path;

use super::Refusal;
use crate::archon_checks::{CheckedArchons, CheckedFile};
use crate::archon_files::{ArchonFiles, archon_stem, archons_dir};
use crate::error::Result;
use crate::machine::DaemonConfig;
use crate::persistent::{ArchonConfig, ArchonSource};
use crate::places::{MachineFiles, Texts};
use crate::project_archons::PROJECT_ARCHONS_DIR;

/// Returns why egregore would refuse the machine config or an archon in `texts`. An archon that already fails on disk
/// blocks no change to another file.
pub(super) fn refusal(machine: &MachineFiles, texts: &Texts) -> Result<Option<Refusal>> {
    if !texts.drafted_paths().any(|path| matters_to_archons(machine, path)) {
        return Ok(None);
    }
    let after = Checked::of(machine, texts)?;
    let before = || Checked::of(machine, &Texts::default());
    if let Err(err) = &after.config
        && (texts.drafted(&machine.config).is_some() || before()?.config.is_ok())
    {
        let archons = archons_dir(&machine.config);
        // The machine config names an archon that is gone, and a file that its own check accepts can still clash with it.
        let path = after.new_failure(texts, || Ok(Vec::new()))?.map(|file| file.path.as_path());
        let of_archon = texts.drafted_paths().find(|path| path.parent() == Some(&archons));
        let path = path.or_else(|| texts.drafted(&machine.config).is_none().then_some(of_archon).flatten());
        return Ok(Some(refused(path.unwrap_or(&machine.config), err)));
    }
    let failure = after.new_failure(texts, || Ok(before()?.files))?;
    Ok(failure.and_then(|file| Some(refused(&file.path, file.archon.as_ref().err()?))))
}

/// Returns whether a change to the file at `path` can stop the machine config or an archon from loading.
fn matters_to_archons(machine: &MachineFiles, path: &Path) -> bool {
    let is_beside_archons = |dir: &Path| dir == archons_dir(&machine.config) || dir.ends_with(PROJECT_ARCHONS_DIR);
    path == machine.config || path.parent().is_some_and(is_beside_archons)
}

fn refused(path: &Path, err: &crate::error::Error) -> Refusal {
    let reason = if let crate::error::Error::Config(reason) = err { reason.clone() } else { err.to_string() };
    Refusal { change: None, path: path.to_path_buf(), reason }
}

/// The machine config and the archon files of `texts`, each with its own result.
struct Checked {
    config: Result<DaemonConfig>,
    files: Vec<CheckedFile>,
}

impl Checked {
    fn of(machine: &MachineFiles, texts: &Texts) -> Result<Self> {
        let text = texts.read(&machine.config)?.unwrap_or_default();
        let CheckedArchons { files, machine_files, config } = CheckedArchons::read_with(&machine.config, &text, texts);
        let failed = files
            .iter()
            .filter(|file| file.archon.is_err() && file.path.parent() == Some(&archons_dir(&machine.config)));
        let stand_ins: Vec<ArchonConfig> = failed.filter_map(|file| stand_in(&file.path)).collect();
        if stand_ins.is_empty() {
            return Ok(Self { config, files });
        }
        let archons = machine_files.archons().iter().cloned().chain(stand_ins).collect();
        let config = DaemonConfig::parse_beside(&text, &ArchonFiles::of(&machine.config, archons));
        Ok(Self { config, files })
    }

    /// Returns the first archon that does not load and either is drafted or loaded in `before`.
    fn new_failure(
        &self,
        texts: &Texts,
        before: impl FnOnce() -> Result<Vec<CheckedFile>>,
    ) -> Result<Option<&CheckedFile>> {
        let failed: Vec<&CheckedFile> = self.files.iter().filter(|file| file.archon.is_err()).collect();
        if let Some(drafted) = failed.iter().find(|file| texts.drafted(&file.path).is_some()) {
            return Ok(Some(drafted));
        }
        if failed.is_empty() {
            return Ok(None);
        }
        let before = before()?;
        let loaded = |file: &CheckedFile| before.iter().any(|old| old.path == file.path && old.archon.is_ok());
        Ok(failed.into_iter().find(|file| loaded(file)))
    }
}

/// Returns an archon without settings in place of the file at `path`, so that the entries of the machine config that
/// name it still load. A file whose name is none for an archon has no entries.
fn stand_in(path: &Path) -> Option<ArchonConfig> {
    let source = ArchonSource::MachineFile(path.to_path_buf());
    let archon = ArchonConfig::without_settings(archon_stem(path).ok()?, source);
    archon.validate().is_ok().then_some(archon)
}
