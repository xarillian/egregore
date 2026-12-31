//! The skills that agents on this machine can use, whether or not one ever did.

use std::collections::BTreeSet;
use std::path::Path;

use egregore_config::environment::baseline_skills;
use egregore_config::library::Shelf;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::roles::Role;

/// Returns the names of the skills that egregore ships, that `home` and the machine config have, and that each
/// configured project has. A project whose folder is missing adds none.
pub(super) fn installed_skills(home: &Path, config: &DaemonConfig) -> BTreeSet<String> {
    let shipped = Role::ALL.iter().flat_map(baseline_skills).map(|skill| skill.name.to_owned());
    let declared: Vec<String> = config
        .agents
        .values()
        .chain(config.projects.iter().flat_map(|project| project.agents.values()))
        .flat_map(|role| role.skills.iter().cloned())
        .collect();
    let of_projects =
        config.projects.iter().flat_map(|project| Shelf::Project { root: &project.path, home }.skills(&[]));
    let found = Shelf::Home(home).skills(&declared).into_iter().chain(of_projects).map(|skill| skill.name);
    shipped.chain(found).collect()
}
