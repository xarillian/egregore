//! Runs the secret guard on one tool call: the shell rules, then a secret scan of the call's text and of every file a
//! forge-writing command sends. Every failure is a refusal, since a harness runs the call when its hook errors.

use std::io;
use std::path::Path;

use egregore_domain::config::ProjectConfig;
use egregore_domain::hooks::HookVerdict;
use egregore_domain::ports::{ScanFailure, SecretFinding, SecretScanner};
use egregore_domain::secret_guard::{
    ShellVerdict, ToolCall, check_shell_command, scanner_missing_refusal, secret_found_refusal, unchecked_refusal,
};

/// Decides whether `call` may run. `project` supplies `[forge].host` and `read_file` reads the files a command sends.
pub fn run_secrets(
    call: &ToolCall,
    project: Option<&ProjectConfig>,
    scanner: &dyn SecretScanner,
    read_file: impl Fn(&Path) -> io::Result<String>,
) -> HookVerdict {
    let (writes_to_forge, files) = match &call.command {
        Some(command) => {
            let forge_host = project.and_then(|config| config.forge.host.as_deref());
            match check_shell_command(command, forge_host) {
                ShellVerdict::Refuse(reason) => return HookVerdict::Refuse(reason),
                ShellVerdict::Scan { writes_to_forge, files } => (writes_to_forge, files),
            }
        }
        None => (false, Vec::new()),
    };
    // Without a scanner only a forge-writing command is refused, so an agent on a machine without one can still work.
    let when_missing = writes_to_forge.then(|| HookVerdict::Refuse(scanner_missing_refusal()));
    if let Some(refusal) = scan_refusal(scanner.scan(&call.text), &call.text_place(), when_missing.as_ref()) {
        return refusal;
    }
    for file in files {
        let path = call.cwd.join(&file);
        let text = match read_file(&path) {
            Ok(text) => text,
            // A missing file fails the command on its own, with nothing sent.
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return HookVerdict::Refuse(unchecked_refusal(&format!("cannot read `{file}`: {err}"))),
        };
        if let Some(refusal) = scan_refusal(scanner.scan(&text), &format!("`{file}`"), when_missing.as_ref()) {
            return refusal;
        }
    }
    HookVerdict::Allow
}

/// Returns the refusal a scan of `place` calls for, if any, answering `when_missing` when no scanner is installed.
fn scan_refusal(
    scanned: Result<Vec<SecretFinding>, ScanFailure>,
    place: &str,
    when_missing: Option<&HookVerdict>,
) -> Option<HookVerdict> {
    match scanned {
        Ok(findings) if findings.is_empty() => None,
        Ok(findings) => {
            let mut rules: Vec<String> = findings.into_iter().map(|finding| finding.rule_id).collect();
            rules.dedup();
            Some(HookVerdict::Refuse(secret_found_refusal(&rules, place)))
        }
        Err(ScanFailure::NotInstalled) => when_missing.cloned(),
        Err(ScanFailure::Failed(reason)) => {
            Some(HookVerdict::Refuse(unchecked_refusal(&format!("the secret scan failed: {reason}"))))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;
    use std::path::{Path, PathBuf};

    use egregore_domain::hooks::HookVerdict;
    use egregore_domain::ports::{ScanFailure, SecretFinding, SecretScanner};
    use egregore_domain::secret_guard::{BETTERLEAKS_MISSING, ToolCall};

    use super::run_secrets;

    const MARKER: &str = "ghs_FAKEFAKEFAKE";

    /// Flags any text holding `MARKER`, the way betterleaks flags a GitHub App token.
    struct MarkerScanner;

    impl SecretScanner for MarkerScanner {
        fn scan(&self, text: &str) -> Result<Vec<SecretFinding>, ScanFailure> {
            Ok(if text.contains(MARKER) {
                vec![SecretFinding { rule_id: "github-app-token".to_owned() }]
            } else {
                Vec::new()
            })
        }
    }

    struct BrokenScanner(ScanFailure);

    impl SecretScanner for BrokenScanner {
        fn scan(&self, _text: &str) -> Result<Vec<SecretFinding>, ScanFailure> {
            Err(self.0.clone())
        }
    }

    fn shell(command: &str) -> ToolCall {
        ToolCall {
            tool: "Bash".to_owned(),
            command: Some(command.to_owned()),
            text: command.to_owned(),
            cwd: PathBuf::from("/wt"),
        }
    }

    fn files(entries: &[(&str, &str)]) -> impl Fn(&Path) -> io::Result<String> {
        let map: BTreeMap<PathBuf, String> =
            entries.iter().map(|(path, text)| (PathBuf::from("/wt").join(path), (*text).to_owned())).collect();
        move |path| map.get(path).cloned().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn refusal(verdict: HookVerdict) -> String {
        match verdict {
            HookVerdict::Refuse(reason) => reason,
            other @ (HookVerdict::Allow | HookVerdict::AllowWithNotice(_)) => {
                panic!("expected a refusal, got {other:?}")
            }
        }
    }

    #[test]
    fn the_2026_12_09_command_is_refused_though_no_secret_appears_in_it() {
        let call = shell("gh issue comment 242 --body \"use the `fake-credential` output here\"");

        let reason = refusal(run_secrets(&call, None, &MarkerScanner, files(&[])));

        assert!(reason.contains("Put the text in a file and pass the file"), "{reason}");
    }

    #[test]
    fn a_secret_in_the_command_text_is_refused_naming_the_rule_and_not_the_value() {
        let call = shell(&format!("echo {MARKER} > notes.txt"));

        let reason = refusal(run_secrets(&call, None, &MarkerScanner, files(&[])));

        assert!(reason.contains("(github-app-token) in the command text"), "{reason}");
        assert!(!reason.contains(MARKER), "{reason}");
    }

    #[test]
    fn a_secret_in_a_body_file_is_refused_naming_the_file() {
        let call = shell("gh issue comment 1 --body-file body.md");
        let body = format!("token {MARKER}\n");

        let reason = refusal(run_secrets(&call, None, &MarkerScanner, files(&[("body.md", &body)])));

        assert!(reason.contains("(github-app-token) in `body.md`"), "{reason}");
        assert!(!reason.contains(MARKER), "{reason}");
    }

    #[test]
    fn a_clean_body_file_is_allowed() {
        let call = shell("gh issue comment 1 --body-file body.md");

        let verdict = run_secrets(&call, None, &MarkerScanner, files(&[("body.md", "All clear.\n")]));

        assert_eq!(verdict, HookVerdict::Allow);
    }

    #[test]
    fn a_body_file_that_does_not_exist_is_left_to_the_command() {
        let call = shell("gh issue comment 1 --body-file missing.md");

        assert_eq!(run_secrets(&call, None, &MarkerScanner, files(&[])), HookVerdict::Allow);
    }

    #[test]
    fn a_secret_in_a_write_call_is_refused() {
        let call = ToolCall {
            tool: "Write".to_owned(),
            command: None,
            text: format!("notes.md\n{MARKER}"),
            cwd: PathBuf::from("/wt"),
        };

        let reason = refusal(run_secrets(&call, None, &MarkerScanner, files(&[])));

        assert!(reason.contains("in the `Write` input"), "{reason}");
    }

    #[test]
    fn the_allowed_credential_prefix_runs() {
        let call = shell("GH_TOKEN=\"$(egregore token)\" gh pr edit 3 --body-file b.md");

        assert_eq!(run_secrets(&call, None, &MarkerScanner, files(&[("b.md", "Body.")])), HookVerdict::Allow);
    }

    #[test]
    fn without_a_scanner_a_forge_command_is_refused_with_the_install_message_and_others_run() {
        let missing = BrokenScanner(ScanFailure::NotInstalled);

        let reason = refusal(run_secrets(&shell("gh issue comment 1 --body-file b.md"), None, &missing, files(&[])));

        assert!(reason.contains(BETTERLEAKS_MISSING), "{reason}");
        assert_eq!(run_secrets(&shell("ls"), None, &missing, files(&[])), HookVerdict::Allow);
    }

    #[test]
    fn a_failing_scanner_refuses_every_call() {
        let failing = BrokenScanner(ScanFailure::Failed("betterleaks exited with 1".to_owned()));

        assert!(refusal(run_secrets(&shell("ls"), None, &failing, files(&[]))).contains("betterleaks exited with 1"));
        assert!(matches!(run_secrets(&shell("gh pr view"), None, &failing, files(&[])), HookVerdict::Refuse(_)));
    }

    #[test]
    fn substitution_sent_to_the_projects_own_forge_host_is_refused() {
        let project = egregore_domain::config::ProjectConfig::parse(
            "[forge]\nkind = \"gitlab\"\nhost = \"https://git.example.com/\"\n",
        )
        .expect("config");
        let call = shell("curl -d \"$(x)\" https://git.example.com/api/v4/projects");

        assert!(matches!(run_secrets(&call, Some(&project), &MarkerScanner, files(&[])), HookVerdict::Refuse(_)));
        assert_eq!(run_secrets(&call, None, &MarkerScanner, files(&[])), HookVerdict::Allow);
    }
}
