//! Local decision models declared in the machine config, and the choice of which classifier a triage run asks.

use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::config::{ClassifierBackendKind, ClassifierConfig, LintFallback};
use crate::error::{Error, Result};

/// Names Jev wherever a decision model name is accepted, so no local model may take it.
pub const JEV: &str = "jev";

const DEFAULT_DECIDE_COMMAND: &str = "chorus-decide";

const CONTEXT_SIZE_FLAG: &str = "--context-size";

/// Context window in tokens that `chorus-decide` gives a model when its command sets no `--context-size`.
const DEFAULT_CONTEXT_SIZE: usize = 4096;

/// Local decision models configured under `[decision]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionConfig {
    /// Names the model triage uses when neither the command line nor the project chooses one.
    pub default: Option<String>,
    /// Local decision models by name, each a model file and the command that serves it.
    #[serde(default)]
    pub models: BTreeMap<String, LocalDecisionModel>,
}

/// Decision model served on this machine by a `chorus-decide`-compatible command.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalDecisionModel {
    /// Absolute path to the model file, passed to `command` as its last argument.
    pub path: PathBuf,
    /// Command that runs the model, with the model path appended as its last argument.
    #[serde(default = "default_decide_command")]
    pub command: Vec<String>,
}

/// Classifier a triage run asks, after weighing the command line, the project manifest, and the machine config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionChoice {
    /// Runs a `[classifier]` backend from the project manifest, or Jev chosen by name.
    Classifier(ClassifierConfig),
    /// Runs a model from `[decision.models]` on this machine.
    Local { name: String, model: LocalDecisionModel },
}

impl LocalDecisionModel {
    /// Returns the context window in tokens that `command` gives the model from `--context-size`, or
    /// `chorus-decide`'s default of 4096.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `--context-size` is the last argument or its value is not a positive integer.
    pub fn context_size(&self) -> Result<usize> {
        context_size_in(&self.command).map_err(Error::Config)
    }
}

impl DecisionConfig {
    /// Checks that each model has a usable name, path, and command, and that `default` names a known model.
    pub(crate) fn validate(&self) -> Result<()> {
        for (name, model) in &self.models {
            validate_model(name, model)?;
        }
        match self.default.as_deref() {
            Some(name) if name != JEV && !self.models.contains_key(name) => Err(unknown_model(name, Some(self))),
            Some(_) | None => Ok(()),
        }
    }
}

/// Chooses the classifier for one triage run.
///
/// The `--decision-model` flag wins, then a project manifest whose `[classifier]` names a backend, then the machine's
/// `[defaults.classifier]` backend, then its `[decision].default`, then the manifest's defaults (Jev). Review triage
/// loads `project` without `[defaults]`. CI has no machine config, so without the flag it always runs the project's
/// `[classifier]`. A project whose backend is `local` goes to [`choose_local_model`] instead.
///
/// # Errors
///
/// Returns [`Error::Config`] when the chosen name is neither `jev` nor a model under `[decision.models]`, or when a
/// `local` project has no local model to run.
pub fn choose_decision_model(
    flag: Option<&str>,
    project: &ClassifierConfig,
    machine: Option<&DecisionConfig>,
) -> Result<DecisionChoice> {
    if project.backend == ClassifierBackendKind::Local {
        let (name, model) = local_model_for(project.table, flag, machine)?;
        return Ok(DecisionChoice::Local { name: name.to_owned(), model: model.clone() });
    }
    if let Some(name) = flag {
        return choice_named(name, project, machine);
    }
    if project.explicit_backend {
        return Ok(DecisionChoice::Classifier(project.clone()));
    }
    match machine.and_then(|decision| decision.default.as_deref()) {
        Some(name) => choice_named(name, project, machine),
        None => Ok(DecisionChoice::Classifier(project.clone())),
    }
}

/// Chooses the local model that judges a project's lints when its chosen decision model cannot be built or fails a
/// call, or returns `None` when the lints have no fallback.
///
/// Only `[lint] fallback = "local"` falls back, to the machine's `[decision].default` when it names a local model. An
/// explicit `--decision-model` gets no fallback, since the caller chose. A project that names no backend already runs
/// the machine's default, and a `local` project runs only local models, so neither has another model to fall back to.
#[must_use]
pub fn choose_lint_fallback(
    fallback: LintFallback,
    flag: Option<&str>,
    project: &ClassifierConfig,
    machine: Option<&DecisionConfig>,
) -> Option<DecisionChoice> {
    if fallback == LintFallback::None
        || flag.is_some()
        || !project.explicit_backend
        || project.backend == ClassifierBackendKind::Local
    {
        return None;
    }
    let decision = machine?;
    let name = decision.default.as_deref()?;
    decision.models.get(name).map(|model| DecisionChoice::Local { name: name.to_owned(), model: model.clone() })
}

/// Chooses the machine model for a project whose `[classifier].backend` is `local` from `--decision-model` or
/// `[decision].default`.
///
/// # Errors
///
/// Returns [`Error::Config`] when the machine has no `[decision]` table or default, when the chosen name is `jev`, or
/// when it names no model under `[decision.models]`. Never falls back to Jev.
pub fn choose_local_model<'a>(
    flag: Option<&'a str>,
    machine: Option<&'a DecisionConfig>,
) -> Result<(&'a str, &'a LocalDecisionModel)> {
    local_model_for("classifier", flag, machine)
}

/// Chooses the model as [`choose_local_model`] does, naming the manifest `table` whose backend is `local` in errors.
fn local_model_for<'a>(
    table: &str,
    flag: Option<&'a str>,
    machine: Option<&'a DecisionConfig>,
) -> Result<(&'a str, &'a LocalDecisionModel)> {
    let local_only = |problem: &str| {
        Error::Config(format!("[{table}].backend = \"local\" runs only local decision models, but {problem}"))
    };
    let Some(decision) = machine else {
        return Err(local_only("the machine config has no [decision] table"));
    };
    let name = match flag {
        Some(JEV) => return Err(local_only("--decision-model jev is refused")),
        Some(name) => name,
        None => match decision.default.as_deref() {
            None => return Err(local_only("the machine config has no [decision].default")),
            Some(JEV) => return Err(local_only("the machine's [decision].default is `jev`")),
            Some(name) => name,
        },
    };
    decision.models.get_key_value(name).map(|(name, model)| (name.as_str(), model)).ok_or_else(|| {
        let known: Vec<&str> = decision.models.keys().map(String::as_str).collect();
        local_only(&format!("unknown local decision model `{name}`; local models: {}", known.join(", ")))
    })
}

fn choice_named(name: &str, project: &ClassifierConfig, machine: Option<&DecisionConfig>) -> Result<DecisionChoice> {
    if name == JEV {
        return Ok(DecisionChoice::Classifier(project.as_jev()));
    }
    machine
        .and_then(|decision| decision.models.get(name))
        .map(|model| DecisionChoice::Local { name: name.to_owned(), model: model.clone() })
        .ok_or_else(|| unknown_model(name, machine))
}

fn unknown_model(name: &str, machine: Option<&DecisionConfig>) -> Error {
    let mut known = vec![JEV];
    known.extend(machine.into_iter().flat_map(|decision| decision.models.keys().map(String::as_str)));
    Error::Config(format!("unknown decision model `{name}`; known models: {}", known.join(", ")))
}

fn validate_model(name: &str, model: &LocalDecisionModel) -> Result<()> {
    let field = format!("decision.models.{name}");
    if name == JEV {
        return Err(Error::Config(format!("[{field}]: the name `{JEV}` is reserved for Jev; pick another name")));
    }
    if name.trim().is_empty() {
        return Err(Error::Config("decision model names must not be empty".to_owned()));
    }
    if !model.path.is_absolute() {
        return Err(Error::Config(format!(
            "{field}.path must be an absolute path to the model file, got `{}`",
            model.path.display()
        )));
    }
    if model.command.is_empty() || model.command.iter().any(|part| part.trim().is_empty()) {
        return Err(Error::Config(format!("{field}.command must be a non-empty command array")));
    }
    context_size_in(&model.command).map_err(|problem| Error::Config(format!("{field}.command: {problem}")))?;
    Ok(())
}

fn context_size_in(command: &[String]) -> std::result::Result<usize, String> {
    let Some(flag) = command.iter().position(|part| part == CONTEXT_SIZE_FLAG) else {
        return Ok(DEFAULT_CONTEXT_SIZE);
    };
    let value = command.get(flag + 1).map(String::as_str);
    value.and_then(|value| value.parse().ok()).filter(|size| *size > 0).ok_or_else(|| {
        let got = value.map_or_else(|| "nothing".to_owned(), |value| format!("`{value}`"));
        format!("{CONTEXT_SIZE_FLAG} needs a positive number of tokens, got {got}")
    })
}

fn default_decide_command() -> Vec<String> {
    vec![DEFAULT_DECIDE_COMMAND.to_owned()]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{DecisionChoice, DecisionConfig, LocalDecisionModel, choose_decision_model, choose_lint_fallback};
    use crate::config::{ClassifierBackendKind, ClassifierConfig, LintFallback, ProjectConfig};
    use crate::error::Error;
    use crate::machine::DaemonConfig;

    const MACHINE: &str = r#"
[decision]
default = "t-decision"

[decision.models.t-decision]
path = "/models/t-decision.gguf"

[decision.models.clef]
path = "/models/clef.gguf"
command = ["/opt/chorus/bin/chorus-decide", "--context-size", "8192"]
"#;

    fn machine() -> DecisionConfig {
        DaemonConfig::parse(MACHINE).expect("machine config").decision.expect("[decision] table")
    }

    fn project(manifest: &str) -> ClassifierConfig {
        ProjectConfig::parse(manifest).expect("manifest").classifier
    }

    fn local(name: &str, path: &str) -> DecisionChoice {
        DecisionChoice::Local {
            name: name.to_owned(),
            model: LocalDecisionModel { path: PathBuf::from(path), command: vec!["chorus-decide".to_owned()] },
        }
    }

    fn config_error(toml: &str) -> String {
        match DaemonConfig::parse(toml) {
            Err(Error::Config(message)) => message,
            other => panic!("expected a config error, got {other:?}"),
        }
    }

    #[test]
    fn flag_beats_a_project_that_names_its_backend() {
        let harness_project = project("[classifier]\nbackend = \"harness\"");

        let choice = choose_decision_model(Some("t-decision"), &harness_project, Some(&machine())).expect("choice");

        assert_eq!(choice, local("t-decision", "/models/t-decision.gguf"));
    }

    #[test]
    fn flag_naming_jev_beats_the_machine_default_and_asks_for_the_default_jev_model() {
        let harness_project = project("[classifier]\nbackend = \"harness\"\nmodel = \"claude-sonnet\"");

        let choice = choose_decision_model(Some("jev"), &harness_project, Some(&machine())).expect("choice");

        let DecisionChoice::Classifier(classifier) = choice else { panic!("expected Jev, got {choice:?}") };
        assert_eq!(classifier.backend, ClassifierBackendKind::Jev);
        assert_eq!(classifier.model, "jev-1.14.0");
    }

    #[test]
    fn project_that_names_jev_beats_the_machine_default() {
        let jev_project = project("[classifier]\nbackend = \"jev\"");

        let choice = choose_decision_model(None, &jev_project, Some(&machine())).expect("choice");

        assert_eq!(choice, DecisionChoice::Classifier(jev_project));
    }

    #[test]
    fn silent_project_falls_through_to_the_machine_default() {
        let silent_project = project("");

        let choice = choose_decision_model(None, &silent_project, Some(&machine())).expect("choice");

        assert_eq!(choice, local("t-decision", "/models/t-decision.gguf"));
    }

    #[test]
    fn silent_project_keeps_its_jev_model_when_the_machine_default_is_jev() {
        let silent_project = project("[classifier]\nmodel = \"jev-2.0.0\"");
        let jev_default = DaemonConfig::parse("[decision]\ndefault = \"jev\"").expect("config").decision;

        let choice = choose_decision_model(None, &silent_project, jev_default.as_ref()).expect("choice");

        let DecisionChoice::Classifier(classifier) = choice else { panic!("expected Jev, got {choice:?}") };
        assert_eq!(classifier.backend, ClassifierBackendKind::Jev);
        assert_eq!(classifier.model, "jev-2.0.0");
    }

    #[test]
    fn without_flag_or_machine_default_triage_runs_the_project_classifier() {
        let silent_project = project("");
        let no_default = DaemonConfig::parse("[decision.models.t-decision]\npath = \"/m.gguf\"").expect("config");

        let without_default = choose_decision_model(None, &silent_project, no_default.decision.as_ref());
        let without_machine_config = choose_decision_model(None, &silent_project, None);

        let expected = DecisionChoice::Classifier(ClassifierConfig::default());
        assert_eq!(without_default.expect("choice"), expected);
        assert_eq!(without_machine_config.expect("choice"), expected);
    }

    #[test]
    fn unknown_flag_names_every_known_model() {
        let result = choose_decision_model(Some("t-decison"), &project(""), Some(&machine()));

        let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
        assert_eq!(message, "unknown decision model `t-decison`; known models: jev, clef, t-decision");
    }

    #[test]
    fn local_flag_without_machine_config_is_unknown() {
        let result = choose_decision_model(Some("t-decision"), &project(""), None);

        let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
        assert_eq!(message, "unknown decision model `t-decision`; known models: jev");
    }

    fn local_only_error(flag: Option<&str>, machine: Option<&DecisionConfig>) -> String {
        match choose_decision_model(flag, &project("[classifier]\nbackend = \"local\""), machine) {
            Err(Error::Config(message)) => message,
            other => panic!("expected a config error, got {other:?}"),
        }
    }

    #[test]
    fn local_project_runs_the_machine_default() {
        let local_project = project("[classifier]\nbackend = \"local\"");

        let choice = choose_decision_model(None, &local_project, Some(&machine())).expect("choice");

        assert_eq!(choice, local("t-decision", "/models/t-decision.gguf"));
    }

    #[test]
    fn local_project_flag_picks_another_local_model() {
        let local_project = project("[classifier]\nbackend = \"local\"");

        let choice = choose_decision_model(Some("clef"), &local_project, Some(&machine())).expect("choice");

        let DecisionChoice::Local { name, model } = choice else { panic!("expected a local model, got {choice:?}") };
        assert_eq!(name, "clef");
        assert_eq!(model.path, PathBuf::from("/models/clef.gguf"));
    }

    #[test]
    fn local_project_without_machine_config_is_refused() {
        let message = local_only_error(None, None);

        assert_eq!(
            message,
            "[classifier].backend = \"local\" runs only local decision models, but the machine config has no [decision] \
             table"
        );
    }

    #[test]
    fn local_project_without_machine_default_is_refused() {
        let no_default = DaemonConfig::parse("[decision.models.clef]\npath = \"/m.gguf\"").expect("config").decision;

        let message = local_only_error(None, no_default.as_ref());

        assert!(message.ends_with("but the machine config has no [decision].default"), "{message}");
    }

    #[test]
    fn local_project_refuses_a_jev_machine_default() {
        let jev_default =
            DaemonConfig::parse("[decision]\ndefault = \"jev\"\n[decision.models.clef]\npath = \"/m.gguf\"")
                .expect("config")
                .decision;

        let message = local_only_error(None, jev_default.as_ref());

        assert!(message.ends_with("but the machine's [decision].default is `jev`"), "{message}");
    }

    #[test]
    fn local_project_refuses_the_jev_flag() {
        let message = local_only_error(Some("jev"), Some(&machine()));

        assert!(message.ends_with("but --decision-model jev is refused"), "{message}");
    }

    #[test]
    fn local_project_flag_naming_an_unknown_model_lists_only_local_models() {
        let message = local_only_error(Some("t-decison"), Some(&machine()));

        assert!(
            message.ends_with("but unknown local decision model `t-decison`; local models: clef, t-decision"),
            "{message}"
        );
    }

    fn jev_project() -> ClassifierConfig {
        project("[classifier]\nbackend = \"jev\"")
    }

    #[test]
    fn local_lint_fallback_is_the_machine_default_for_a_project_that_names_its_backend() {
        let fallback = choose_lint_fallback(LintFallback::Local, None, &jev_project(), Some(&machine()));

        assert_eq!(fallback, Some(local("t-decision", "/models/t-decision.gguf")));
    }

    #[test]
    fn lints_never_fall_back_by_default() {
        let fallback = choose_lint_fallback(LintFallback::None, None, &jev_project(), Some(&machine()));

        assert_eq!(fallback, None);
    }

    #[test]
    fn explicit_decision_model_has_no_lint_fallback() {
        let fallback = choose_lint_fallback(LintFallback::Local, Some("jev"), &jev_project(), Some(&machine()));

        assert_eq!(fallback, None);
    }

    #[test]
    fn project_without_a_named_backend_has_no_lint_fallback_since_it_already_runs_the_machine_default() {
        let fallback = choose_lint_fallback(LintFallback::Local, None, &project(""), Some(&machine()));

        assert_eq!(fallback, None);
    }

    #[test]
    fn local_project_has_no_lint_fallback() {
        let local_project = project("[classifier]\nbackend = \"local\"");

        let fallback = choose_lint_fallback(LintFallback::Local, None, &local_project, Some(&machine()));

        assert_eq!(fallback, None);
    }

    #[test]
    fn machine_without_a_local_default_has_no_lint_fallback() {
        let jev_default =
            DaemonConfig::parse("[decision]\ndefault = \"jev\"\n[decision.models.clef]\npath = \"/m.gguf\"")
                .expect("config")
                .decision;
        let no_default = DaemonConfig::parse("[decision.models.clef]\npath = \"/m.gguf\"").expect("config").decision;

        assert_eq!(choose_lint_fallback(LintFallback::Local, None, &jev_project(), jev_default.as_ref()), None);
        assert_eq!(choose_lint_fallback(LintFallback::Local, None, &jev_project(), no_default.as_ref()), None);
        assert_eq!(choose_lint_fallback(LintFallback::Local, None, &jev_project(), None), None);
    }

    #[test]
    fn decision_table_parses_models_with_default_and_explicit_commands() {
        let decision = machine();

        assert_eq!(decision.default.as_deref(), Some("t-decision"));
        assert_eq!(decision.models["t-decision"].command, vec!["chorus-decide"]);
        assert_eq!(decision.models["clef"].path, PathBuf::from("/models/clef.gguf"));
        assert_eq!(decision.models["clef"].command, vec!["/opt/chorus/bin/chorus-decide", "--context-size", "8192"]);
    }

    #[test]
    fn machine_config_without_decision_table_has_no_decision_models() {
        assert_eq!(DaemonConfig::parse("").expect("empty config").decision, None);
    }

    #[test]
    fn default_may_name_jev() {
        let decision = DaemonConfig::parse("[decision]\ndefault = \"jev\"").expect("config").decision;

        assert_eq!(decision.and_then(|d| d.default).as_deref(), Some("jev"));
    }

    #[test]
    fn model_named_jev_is_rejected_as_reserved() {
        let message = config_error("[decision.models.jev]\npath = \"/m.gguf\"");

        assert!(message.contains("`jev` is reserved"), "{message}");
    }

    #[test]
    fn unknown_default_is_rejected_naming_the_known_models() {
        let message = config_error("[decision]\ndefault = \"clef\"\n[decision.models.t-decision]\npath = \"/m.gguf\"");

        assert_eq!(message, "unknown decision model `clef`; known models: jev, t-decision");
    }

    #[test]
    fn model_without_path_is_rejected() {
        let message = config_error("[decision.models.t-decision]\ncommand = [\"chorus-decide\"]");

        assert!(message.contains("missing field `path`"), "{message}");
    }

    #[test]
    fn relative_model_path_is_rejected() {
        let message = config_error("[decision.models.t-decision]\npath = \"models/m.gguf\"");

        assert!(message.contains("decision.models.t-decision.path must be an absolute path"), "{message}");
    }

    #[test]
    fn empty_or_blank_commands_are_rejected() {
        let empty = config_error("[decision.models.t-decision]\npath = \"/m.gguf\"\ncommand = []");
        let blank =
            config_error("[decision.models.t-decision]\npath = \"/m.gguf\"\ncommand = [\"chorus-decide\", \" \"]");

        assert!(empty.contains("decision.models.t-decision.command must be a non-empty command array"), "{empty}");
        assert!(blank.contains("decision.models.t-decision.command must be a non-empty command array"), "{blank}");
    }

    fn model_running(command: &[&str]) -> LocalDecisionModel {
        LocalDecisionModel { path: "/m.gguf".into(), command: command.iter().map(|part| (*part).to_owned()).collect() }
    }

    #[test]
    fn context_size_is_the_value_after_the_context_size_flag() {
        let model = model_running(&["chorus-decide", "--context-size", "16384", "--verbose"]);

        assert_eq!(model.context_size().expect("context size"), 16384);
    }

    #[test]
    fn command_without_a_context_size_gets_the_chorus_decide_default() {
        let model = model_running(&["chorus-decide"]);

        assert_eq!(model.context_size().expect("context size"), 4096);
    }

    #[test]
    fn context_size_that_is_not_a_positive_number_is_rejected_at_parse_time() {
        let zero = config_error(
            "[decision.models.clef]\npath = \"/m.gguf\"\ncommand = [\"chorus-decide\", \"--context-size\", \"0\"]",
        );
        let missing = config_error(
            "[decision.models.clef]\npath = \"/m.gguf\"\ncommand = [\"chorus-decide\", \"--context-size\"]",
        );

        assert!(
            zero.contains("decision.models.clef.command: --context-size needs a positive number of tokens"),
            "{zero}"
        );
        assert!(zero.contains("got `0`"), "{zero}");
        assert!(missing.contains("got nothing"), "{missing}");
    }

    #[test]
    fn blank_model_name_is_rejected() {
        let message = config_error("[decision.models.\" \"]\npath = \"/m.gguf\"");

        assert_eq!(message, "decision model names must not be empty");
    }
}
