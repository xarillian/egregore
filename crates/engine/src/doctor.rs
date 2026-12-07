//! Repository configuration and guardrail health diagnostics (`egregore diagnose`).

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use egregore_domain::config::{ClassifierBackendKind, ForgeKind, ProjectConfig};
use egregore_domain::decision::{DecisionConfig, LocalDecisionModel, choose_local_model};
use egregore_domain::guardrails::{covers, listed_patterns};
use egregore_domain::ports::CodeForge;
use egregore_domain::triage::classifiers::{LINTS_DIR, load_issue_classifiers, load_lints, load_review_classifiers};

use crate::merge_gate::check_merge_gate;

/// Result of one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Fail,
    /// The check could not run, so it neither passed nor failed.
    Skip,
}

/// Single diagnostic finding produced by `egregore diagnose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFinding {
    pub check: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Checks local repository configuration, guardrails, protected list, classifiers, triage secrets, and the merge gate.
///
/// `forge` is the forge to read the triage environment and the default branch's rulesets from, or the reason it is
/// unavailable.
#[must_use]
pub fn run_doctor(repo_path: &Path, forge: std::result::Result<&dyn CodeForge, &str>) -> Vec<DoctorFinding> {
    let mut findings = Vec::new();
    let config = ProjectConfig::load_from_repo(repo_path);

    match &config {
        Ok(cfg) => {
            findings.push(DoctorFinding {
                check: "manifest".to_owned(),
                status: CheckStatus::Pass,
                detail: format!(".agents/egregore.toml parsed (default_branch={})", cfg.default_branch),
            });
            findings.push(check_triage_secrets(cfg, forge));
            findings.push(check_merge_gate(forge, &cfg.default_branch));
        }
        Err(err) => findings.push(DoctorFinding {
            check: "manifest".to_owned(),
            status: CheckStatus::Fail,
            detail: err.to_string(),
        }),
    }

    let guardrails_path = repo_path.join(".agents/guardrails");
    match fs::read_to_string(&guardrails_path) {
        Ok(raw) => {
            let patterns = listed_patterns(&raw);
            if patterns.is_empty() {
                findings.push(DoctorFinding {
                    check: "guardrails".to_owned(),
                    status: CheckStatus::Fail,
                    detail: ".agents/guardrails defines no patterns".to_owned(),
                });
            } else {
                findings.push(DoctorFinding {
                    check: "guardrails".to_owned(),
                    status: CheckStatus::Pass,
                    detail: format!(".agents/guardrails defines {} patterns", patterns.len()),
                });
            }
            let forge = config.as_ref().ok().map(|cfg| cfg.forge.kind);
            findings.push(check_guardrail_coverage(&patterns, forge, repo_path));
        }
        Err(err) => findings.push(DoctorFinding {
            check: "guardrails".to_owned(),
            status: CheckStatus::Fail,
            detail: format!("missing .agents/guardrails: {err}"),
        }),
    }

    let protected_path = repo_path.join(".agents/protected");
    match fs::read_to_string(&protected_path) {
        Ok(raw) if !listed_patterns(&raw).is_empty() => findings.push(DoctorFinding {
            check: "protected".to_owned(),
            status: CheckStatus::Pass,
            detail: format!(".agents/protected defines {} patterns", listed_patterns(&raw).len()),
        }),
        Ok(_) => findings.push(DoctorFinding {
            check: "protected".to_owned(),
            status: CheckStatus::Fail,
            detail: ".agents/protected defines no patterns".to_owned(),
        }),
        Err(err) => findings.push(DoctorFinding {
            check: "protected".to_owned(),
            status: CheckStatus::Fail,
            detail: format!("missing .agents/protected: {err}"),
        }),
    }

    let classifier_disabled = matches!(&config, Ok(cfg) if cfg.classifier.backend == ClassifierBackendKind::None);
    findings.push(check_lints(repo_path, config.as_ref().ok().map(|cfg| cfg.classifier.backend)));
    if classifier_disabled {
        findings.push(DoctorFinding {
            check: "classifiers".to_owned(),
            status: CheckStatus::Pass,
            detail: "classifier backend is `none`; skipping YAML classifier checks".to_owned(),
        });
        return findings;
    }

    match load_issue_classifiers(repo_path) {
        Ok(map) => findings.push(DoctorFinding {
            check: "issue-classifiers".to_owned(),
            status: CheckStatus::Pass,
            detail: format!("validated {} issue classifier(s)", map.len()),
        }),
        Err(err) => findings.push(DoctorFinding {
            check: "issue-classifiers".to_owned(),
            status: CheckStatus::Fail,
            detail: err.to_string(),
        }),
    }

    match load_review_classifiers(repo_path) {
        Ok(map) => findings.push(DoctorFinding {
            check: "review-classifiers".to_owned(),
            status: CheckStatus::Pass,
            detail: format!("validated {} review classifier(s)", map.len()),
        }),
        Err(err) => findings.push(DoctorFinding {
            check: "review-classifiers".to_owned(),
            status: CheckStatus::Fail,
            detail: err.to_string(),
        }),
    }

    findings
}

/// Validates the lints in `.agents/lints/`. A repository without lints passes, since lints are optional and the check
/// ran; a project without a decision model fails, since `egregore lint` cannot judge its lints.
fn check_lints(repo_path: &Path, backend: Option<ClassifierBackendKind>) -> DoctorFinding {
    let finding = |status, detail: String| DoctorFinding { check: "lints".to_owned(), status, detail };
    match load_lints(repo_path) {
        Ok(None) => {
            finding(CheckStatus::Pass, format!("no {LINTS_DIR}/ directory, so `egregore lint` has nothing to judge"))
        }
        Ok(Some(_)) if backend == Some(ClassifierBackendKind::None) => {
            finding(CheckStatus::Fail, "lints need a decision model, but [classifier].backend is `none`".to_owned())
        }
        Ok(Some(lints)) => finding(CheckStatus::Pass, format!("validated {} lint(s)", lints.len())),
        Err(err) => finding(CheckStatus::Fail, err.to_string()),
    }
}

/// Checks that the guardrails cover the protected list, classifiers, manifest, and the forge's CI entry point.
///
/// `forge` is `None` when the manifest failed to load; the manifest check reports that, and the CI path is skipped
/// rather than guessed. A repository at `repo_path` with `.agents/lints/` must cover it too, since an agent climbing
/// against a lint must not be able to weaken it.
fn check_guardrail_coverage(patterns: &[&str], forge: Option<ForgeKind>, repo_path: &Path) -> DoctorFinding {
    let ci_entry_point = forge.map(ForgeKind::ci_entry_point);
    let lints_probe = format!("{LINTS_DIR}/rubric.yml");
    let required = [".agents/protected", ".agents/classifiers/issues/scope.yml", ".agents/egregore.toml"];
    let uncovered: Vec<&str> = required
        .into_iter()
        .chain(ci_entry_point)
        .chain(repo_path.join(LINTS_DIR).is_dir().then_some(lints_probe.as_str()))
        .filter(|rel| !patterns.iter().any(|p| covers(p, Path::new(rel))))
        .collect();
    let check = "guardrail-coverage".to_owned();
    if !uncovered.is_empty() {
        let detail = format!("guardrails do not cover: {}", uncovered.join(", "));
        return DoctorFinding { check, status: CheckStatus::Fail, detail };
    }
    let detail = match ci_entry_point {
        Some(path) => format!("guardrails cover protected list, classifiers, manifest, and CI entry point {path}"),
        None => "guardrails cover protected list, classifiers, and manifest; CI entry point unknown".to_owned(),
    };
    DoctorFinding { check, status: CheckStatus::Pass, detail }
}

/// Checks each local decision model in the machine config: its model file exists and its command resolves on
/// `search_path`. A project whose classifier `backend` is `local` also needs the machine's default to name one.
///
/// `machine` is the machine config's `[decision]` table (`None` when it has none), or why the machine config could not
/// be read. `backend` is `None` when the project manifest could not be read.
#[must_use]
pub fn check_decision_models(
    machine: std::result::Result<Option<&DecisionConfig>, &str>,
    backend: Option<ClassifierBackendKind>,
    search_path: Option<&OsStr>,
) -> Vec<DoctorFinding> {
    let decision = match machine {
        Err(reason) => {
            return vec![DoctorFinding {
                check: "machine-config".to_owned(),
                status: CheckStatus::Fail,
                detail: reason.to_owned(),
            }];
        }
        Ok(decision) => decision,
    };
    let local_default =
        backend.filter(|kind| *kind == ClassifierBackendKind::Local).map(|_| check_local_default(decision));
    let models = decision.into_iter().flat_map(|decision| {
        decision
            .models
            .iter()
            .map(|(name, model)| check_decision_model(name, model, decision.default.as_deref(), search_path))
    });
    local_default.into_iter().chain(models).collect()
}

/// Checks that the machine's `[decision].default` names a local model for a project that never runs Jev.
fn check_local_default(machine: Option<&DecisionConfig>) -> DoctorFinding {
    let check = "local-backend".to_owned();
    match choose_local_model(None, machine) {
        Ok((name, _)) => DoctorFinding {
            check,
            status: CheckStatus::Pass,
            detail: format!("triage runs the machine default `{name}`"),
        },
        Err(err) => DoctorFinding { check, status: CheckStatus::Fail, detail: err.to_string() },
    }
}

fn check_decision_model(
    name: &str,
    model: &LocalDecisionModel,
    default: Option<&str>,
    search_path: Option<&OsStr>,
) -> DoctorFinding {
    let mut problems = Vec::new();
    if !model.path.is_file() {
        problems.push(format!("model file {} is missing", model.path.display()));
    }
    if let Some(program) = model.command.first()
        && !command_found(program, search_path)
    {
        problems.push(format!("`{program}` is not on PATH"));
    }
    let check = format!("decision:{name}");
    if problems.is_empty() {
        let marker = if default == Some(name) { " (default)" } else { "" };
        let detail = format!("{} runs {}{marker}", model.command.join(" "), model.path.display());
        DoctorFinding { check, status: CheckStatus::Pass, detail }
    } else {
        DoctorFinding { check, status: CheckStatus::Fail, detail: problems.join("; ") }
    }
}

/// Returns whether `program` names a file, either as a path or as a bare name found in a `search_path` directory.
fn command_found(program: &str, search_path: Option<&OsStr>) -> bool {
    let program = Path::new(program);
    if program.components().count() > 1 {
        return program.is_file();
    }
    search_path.is_some_and(|paths| env::split_paths(paths).any(|dir| dir.join(program).is_file()))
}

/// Checks that the triage environment named in the manifest holds every secret the classifier backend needs.
fn check_triage_secrets(config: &ProjectConfig, forge: std::result::Result<&dyn CodeForge, &str>) -> DoctorFinding {
    let finding = |status, detail: String| DoctorFinding { check: "triage-secrets".to_owned(), status, detail };
    let environment = &config.triage.environment;
    let required = config.classifier.backend.required_triage_secrets();
    if required.is_empty() {
        return finding(CheckStatus::Pass, "classifier backend needs no triage secrets".to_owned());
    }
    let forge = match forge {
        Ok(forge) => forge,
        Err(reason) => return finding(CheckStatus::Skip, format!("cannot read the forge: {reason}")),
    };
    let repo = forge.repo_id();
    match forge.environment_secret_names(environment) {
        Err(err) => finding(CheckStatus::Skip, format!("cannot read the forge: {err}")),
        Ok(None) => finding(CheckStatus::Fail, format!("environment `{environment}` does not exist in {repo}")),
        Ok(Some(names)) => {
            let missing: Vec<&str> = required.iter().copied().filter(|name| !names.iter().any(|n| n == name)).collect();
            if missing.is_empty() {
                finding(CheckStatus::Pass, format!("environment `{environment}` has {}", required.join(", ")))
            } else {
                finding(CheckStatus::Fail, format!("environment `{environment}` is missing {}", missing.join(", ")))
            }
        }
    }
}
