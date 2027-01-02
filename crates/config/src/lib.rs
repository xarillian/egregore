#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Composed machine and project configuration, migrations, and JSON schema generation for Egregore.

pub mod aeon;
pub mod archon_checks;
pub mod archon_files;
pub mod changed_lines;
pub mod changes;
pub mod compose;
pub mod config;
pub mod context_limit;
pub mod decision;
pub mod edit;
pub mod environment;
pub mod issue_status;
pub mod issue_templates;
pub(crate) mod keyed;
pub mod labels;
pub mod library;
pub mod machine;
pub mod migration;
pub mod notify;
pub mod persistent;
pub mod placeholders;
pub mod places;
pub mod project_archons;
pub mod prompts;
pub mod queue;
pub mod resolved;
pub mod roles;
pub mod rules;
pub mod sandbox;
pub mod schema;
pub mod secrets;
pub mod settings;
pub mod share;
pub mod stage;
pub mod strata;
pub mod subscription;
pub mod template;
pub mod templates;
pub mod undo;

pub use archon_files::{ArchonFiles, MachineText};
pub use egregore_contracts::error::{self, Error, Result};
pub use machine::{
    DEFAULT_STALL_MINUTES, DaemonConfig, GitHubAppConfig, HarnessPoolEntry, Identity, ProjectEntry, ScheduleConfig,
};
pub use persistent::{ArchonConfig, ArchonSource};
