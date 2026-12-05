//! Repository configuration and guardrail health diagnostics (`egregore doctor`).

use std::fs;
use std::path::Path;

use egregore_domain::config::{ClassifierBackendKind, ProjectConfig};
use egregore_domain::guardrails::{covers, listed_patterns};
use egregore_domain::triage::classifiers::{load_issue_classifiers, load_review_classifiers};

/// Pass/fail result for one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Fail,
}

/// Single diagnostic finding produced by `egregore doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFinding {
    pub check: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Checks local repository configuration, guardrails, protected list, and classifiers.
#[must_use]
pub fn run_doctor(repo_path: &Path) -> Vec<DoctorFinding> {
    let mut findings = Vec::new();
    let config = ProjectConfig::load_from_repo(repo_path);

    match &config {
        Ok(cfg) => findings.push(DoctorFinding {
            check: "manifest".to_owned(),
            status: CheckStatus::Pass,
            detail: format!(".agents/egregore.toml parsed (default_branch={})", cfg.default_branch),
        }),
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
                ".github/workflows/egregore-review-triage.yml",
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
