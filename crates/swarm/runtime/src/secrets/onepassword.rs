//! Reads 1Password secret references with one `op inject` call, so 1Password asks to authorize once.

use std::path::Path;
use std::process::Command;

use egregore_config::secrets::Secret;
use egregore_contracts::error::{Error, Result};

use super::output_within;

/// Returns the value of each `(secret, reference)`, read together.
///
/// `op inject` fills a `NAME={{ op://... }}` template, one line per secret. A value that spans lines would break the
/// template apart, so one is refused rather than cut.
pub(super) fn read_all(op: &Path, references: &[(Secret, &str)]) -> Result<Vec<(Secret, String)>> {
    if references.is_empty() {
        return Ok(Vec::new());
    }
    let template: String =
        references.iter().map(|(secret, reference)| format!("{}={{{{ {reference} }}}}\n", secret.name())).collect();
    let filled = inject(op, &template)?;
    let lines: Vec<&str> = filled.lines().collect();
    if lines.len() != references.len() {
        return Err(Error::Config(
            "1Password returned a value that spans lines; egregore reads single-line secrets only".to_owned(),
        ));
    }
    references
        .iter()
        .zip(lines)
        .map(|((secret, _), line)| {
            let value = line
                .strip_prefix(secret.name())
                .and_then(|rest| rest.strip_prefix('='))
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| Error::Config(format!("1Password returned no value for {secret}")))?;
            Ok((*secret, value.trim().to_owned()))
        })
        .collect()
}

fn inject(op: &Path, template: &str) -> Result<String> {
    let needed_for = "the secrets file names 1Password references";
    let output = output_within(Command::new(op).arg("inject"), op, needed_for, template)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Config(format!("1Password (`op inject`) failed: {}", stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
