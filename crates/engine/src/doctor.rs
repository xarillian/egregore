//! Repository configuration and guardrail health diagnostics (`egregore doctor`).

use std::fs;
use std::path::Path;

use egregore_domain::config::{ClassifierBackendKind, ProjectConfig};
use egregore_domain::guardrails::{covers, listed_patterns};
use egregore_domain::ports::CodeForge;
use egregore_domain::triage::classifiers::{load_issue_classifiers, load_review_classifiers};

/// Result of one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Fail,
    /// The check could not run, so it neither passed nor failed.
    Skip,
}

/// Single diagnostic finding produced by `egregore doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFinding {
    pub check: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Checks local repository configuration, guardrails, protected list, classifiers, and triage secrets.
///
/// `forge` is the forge to read the triage environment from, or the reason it is unavailable.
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

            let required_covered = [
                ".agents/protected",
                ".agents/classifiers/issues/scope.yml",
                ".agents/egregore.toml",
                ".github/workflows/egregore.yml",
            ];
            let uncovered: Vec<&str> = required_covered
                .into_iter()
                .filter(|rel| !patterns.iter().any(|p| covers(p, Path::new(rel))))
                .collect();
            if uncovered.is_empty() {
                findings.push(DoctorFinding {
                    check: "guardrail-coverage".to_owned(),
                    status: CheckStatus::Pass,
                    detail: "guardrails cover protected list, classifiers, manifest, and workflows".to_owned(),
                });
            } else {
                findings.push(DoctorFinding {
                    check: "guardrail-coverage".to_owned(),
                    status: CheckStatus::Fail,
                    detail: format!("guardrails do not cover: {}", uncovered.join(", ")),
                });
            }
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
