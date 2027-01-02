//! Local Strata servers that serve a `pi` agent's model, configured as `[strata."<model>"]` in the machine config.

use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::keyed::Keyed;
use egregore_contracts::{MODEL_LABEL, TerminalInfo, archon_in, is_busy_status};

/// The only harness whose models a Strata server serves.
pub const PI_HARNESS: &str = "pi";

/// One `[strata."<model>"]` entry: a pi model that a local Strata server serves, and the command that starts the
/// server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrataModel {
    /// Full pi model id, `<provider>/<served id>`, such as `llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs`.
    pub model: String,
    /// Argv that starts the server and exits once it is ready.
    pub serve: Vec<String>,
    /// Server root that answers `/v1/models`.
    pub base_url: String,
    /// Seconds `serve` and the server get to serve the model before the launch is refused.
    pub ready_timeout_secs: u64,
    /// Host `MemAvailable`, in GiB, below which egregore refuses to start the server.
    pub min_free_ram_gib: u64,
    /// Argv that stops a server `serve` started. Without it, egregore leaves every server running.
    pub stop: Option<Vec<String>>,
    /// Minutes a server egregore started may go unused before the running daemon stops it. Zero never stops it
    /// while the daemon runs.
    pub idle_stop_minutes: u64,
}

/// Fields under a `[strata."<model>"]` table.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StrataFields {
    /// Command that starts the server when no server answers. It must exit once the server is ready.
    serve: Vec<String>,
    /// URL where the server answers OpenAI-compatible requests.
    #[serde(default = "default_base_url")]
    base_url: String,
    /// Seconds `serve` and the server get to serve the model before the launch is refused.
    #[serde(default = "default_ready_timeout_secs")]
    ready_timeout_secs: u64,
    /// GiB of free memory the machine must have before egregore runs `serve`.
    #[serde(default = "default_min_free_ram_gib")]
    min_free_ram_gib: u64,
    /// Command that stops a server that egregore started. Without it, egregore leaves every server running.
    stop: Option<Vec<String>>,
    /// Minutes a server that egregore started may go unused before the running daemon stops it. Zero keeps it running until the daemon stops.
    #[serde(default = "default_idle_stop_minutes")]
    idle_stop_minutes: u64,
}

impl Keyed for StrataModel {
    type Fields = StrataFields;

    fn from_keyed(model: String, fields: StrataFields) -> Self {
        Self {
            model,
            serve: fields.serve,
            base_url: fields.base_url,
            ready_timeout_secs: fields.ready_timeout_secs,
            min_free_ram_gib: fields.min_free_ram_gib,
            stop: fields.stop,
            idle_stop_minutes: fields.idle_stop_minutes,
        }
    }
}

/// What a server root answered at `/v1/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerAnswer {
    /// Nothing accepted the connection.
    NotListening,
    /// The ids the server lists.
    Models(Vec<String>),
    /// The server answered with an error or something unreadable, as Strata does while it loads.
    Unready(String),
}

/// Whether a server serves an entry's model, judged from its [`ServerAnswer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Serving,
    Stopped,
    Loading,
    /// A server egregore must leave alone serves these other models.
    ServesOther(Vec<String>),
}

impl StrataModel {
    /// Returns the provider part of `model`, before the first `/`.
    #[must_use]
    pub fn provider(&self) -> &str {
        self.model.split_once('/').map_or("", |(provider, _)| provider)
    }

    /// Returns the id the server lists at `/v1/models`: the part of `model` after the first `/`.
    #[must_use]
    pub fn served_id(&self) -> &str {
        self.model.split_once('/').map_or("", |(_, id)| id)
    }

    /// Returns the `/v1/models` URL under `base_url`.
    #[must_use]
    pub fn models_url(&self) -> String {
        format!("{}/v1/models", self.base_url.trim_end_matches('/'))
    }

    /// Judges whether `answer` shows the server serving this entry's model.
    #[must_use]
    pub fn judge(&self, answer: &ServerAnswer) -> Readiness {
        match answer {
            ServerAnswer::NotListening => Readiness::Stopped,
            ServerAnswer::Models(ids) if ids.iter().any(|id| id == self.served_id()) => Readiness::Serving,
            ServerAnswer::Models(ids) if !ids.is_empty() => Readiness::ServesOther(ids.clone()),
            ServerAnswer::Models(_) | ServerAnswer::Unready(_) => Readiness::Loading,
        }
    }

    /// Returns the addresses of the terminals whose agent runs on this entry's model. An archon uses it only in a turn,
    /// because its terminal stays open between them and its next wake starts the server again.
    #[must_use]
    pub fn users(&self, terminals: &[TerminalInfo]) -> Vec<String> {
        terminals
            .iter()
            .filter(|terminal| terminal.labels.get(MODEL_LABEL).is_some_and(|model| model.trim() == self.model))
            .filter(|terminal| archon_in(terminal).is_none() || !rests(terminal))
            .map(|terminal| terminal.address.clone())
            .collect()
    }

    /// Returns whether a server unused for `idle` has gone unused long enough for the running daemon to stop it.
    #[must_use]
    pub fn idle_long_enough(&self, idle: Duration) -> bool {
        self.idle_stop_minutes > 0 && idle >= Duration::from_secs(self.idle_stop_minutes.saturating_mul(60))
    }

    /// Checks that `available_gib` of host RAM meets this entry's floor for starting the server.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming both figures when `available_gib` is below `min_free_ram_gib`.
    pub fn check_ram_headroom(&self, available_gib: u64) -> Result<()> {
        if available_gib >= self.min_free_ram_gib {
            return Ok(());
        }
        Err(Error::Config(format!(
            "strata {}: host has {available_gib} GiB of RAM available and starting the server needs {} GiB, so \
             egregore did not start it",
            self.model, self.min_free_ram_gib
        )))
    }

    fn validate(&self) -> Result<()> {
        let problem = if self.provider().trim().is_empty() || self.served_id().trim().is_empty() {
            Some("model must be <provider>/<id>")
        } else if self.serve.first().is_none_or(|program| program.trim().is_empty()) {
            Some("serve must name a program")
        } else if self.stop.as_ref().is_some_and(|stop| stop.first().is_none_or(|program| program.trim().is_empty())) {
            Some("stop must name a program")
        } else if self.base_url.trim().is_empty() {
            Some("base_url must not be empty")
        } else if self.ready_timeout_secs == 0 {
            Some("ready_timeout_secs must be greater than zero")
        } else if self.min_free_ram_gib == 0 {
            Some("min_free_ram_gib must be greater than zero")
        } else {
            None
        };
        problem.map_or(Ok(()), |problem| Err(Error::Config(format!("strata `{}`: {problem}", self.model))))
    }
}

/// Checks every `[strata."<model>"]` entry. TOML itself refuses a model listed twice.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the first entry that is malformed.
pub fn validate_entries(entries: &[StrataModel]) -> Result<()> {
    entries.iter().try_for_each(StrataModel::validate)
}

/// Returns the entry whose server serves `model` when `harness` is pi.
#[must_use]
pub fn strata_model_for<'a>(entries: &'a [StrataModel], harness: &str, model: &str) -> Option<&'a StrataModel> {
    if harness != PI_HARNESS {
        return None;
    }
    entries.iter().find(|entry| entry.model == model.trim())
}

fn default_base_url() -> String {
    "http://127.0.0.1:8080".to_owned()
}

const fn default_ready_timeout_secs() -> u64 {
    300
}

const fn default_min_free_ram_gib() -> u64 {
    12
}

const fn default_idle_stop_minutes() -> u64 {
    30
}

/// Returns whether the harness in `terminal` reported that its turn is over. It reports nothing while it starts.
fn rests(terminal: &TerminalInfo) -> bool {
    !terminal.status_state.is_empty() && !is_busy_status(&terminal.status_state)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::machine::DaemonConfig;
    use egregore_contracts::{ARCHON_LABEL, MODEL_LABEL, TerminalActivity, TerminalInfo};

    use super::{Readiness, ServerAnswer, StrataModel, strata_model_for, validate_entries};

    const MODEL: &str = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs";

    fn entry() -> StrataModel {
        let config = DaemonConfig::parse(&format!("[strata.\"{MODEL}\"]\nserve = [\"strata\", \"launch\"]\n"));
        config.expect("config").strata.remove(0)
    }

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn an_entry_defaults_to_the_local_port_five_minutes_and_twelve_gib() {
        let entry = entry();

        assert_eq!(entry.base_url, "http://127.0.0.1:8080");
        assert_eq!(entry.ready_timeout_secs, 300);
        assert_eq!(entry.min_free_ram_gib, 12);
        assert_eq!(entry.models_url(), "http://127.0.0.1:8080/v1/models");
    }

    #[test]
    fn an_entry_has_no_stop_command_and_waits_thirty_idle_minutes_by_default() {
        // Execute
        let entry = entry();

        // Assert
        assert_eq!(entry.stop, None);
        assert_eq!(entry.idle_stop_minutes, 30);
    }

    fn terminal(address: &str, model: Option<&str>) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from("/"),
            status_state: "working".to_owned(),
            labels: model.into_iter().map(|model| (MODEL_LABEL.to_owned(), model.to_owned())).collect(),
            activity: TerminalActivity::default(),
        }
    }

    #[test]
    fn the_users_of_a_server_are_the_terminals_labelled_with_its_model() {
        // Setup
        let terminals = [terminal("t-pi", Some(MODEL)), terminal("t-claude", Some("opus")), terminal("t-shell", None)];

        // Execute
        let users = entry().users(&terminals);

        // Assert
        assert_eq!(users, ["t-pi"]);
    }

    #[test]
    fn an_archon_uses_the_server_of_its_model_until_its_turn_ends() {
        // Setup
        let archon_in = |state: &str| {
            let mut archon = terminal(state, Some(MODEL));
            state.clone_into(&mut archon.status_state);
            drop(archon.labels.insert(ARCHON_LABEL.to_owned(), "herald".to_owned()));
            archon
        };
        let terminals = ["", "working", "blocked", "done", "idle", "error"].map(archon_in);

        // Execute
        let users = entry().users(&terminals);

        // Assert
        assert_eq!(users, ["", "working", "blocked"]);
    }

    #[test]
    fn a_server_is_idle_long_enough_after_its_minutes_and_never_at_zero() {
        // Setup
        let thirty = entry();
        let never = StrataModel { idle_stop_minutes: 0, ..entry() };

        // Execute
        let early = thirty.idle_long_enough(Duration::from_secs(29 * 60 + 59));
        let due = thirty.idle_long_enough(Duration::from_secs(30 * 60));
        let at_zero = never.idle_long_enough(Duration::from_secs(u64::MAX));

        // Assert
        assert!(!early);
        assert!(due);
        assert!(!at_zero);
    }

    #[test]
    fn the_served_id_drops_only_the_provider() {
        let entry = StrataModel { model: "llama.cpp/org/model".to_owned(), ..entry() };

        assert_eq!(entry.provider(), "llama.cpp");
        assert_eq!(entry.served_id(), "org/model");
    }

    #[test]
    fn the_models_url_tolerates_a_trailing_slash() {
        let entry = StrataModel { base_url: "http://host:9000/".to_owned(), ..entry() };

        assert_eq!(entry.models_url(), "http://host:9000/v1/models");
    }

    #[test]
    fn only_a_pi_launch_of_the_same_model_matches() {
        let entries = [entry()];

        assert_eq!(strata_model_for(&entries, "pi", &format!(" {MODEL} ")), Some(&entries[0]));
        assert_eq!(strata_model_for(&entries, "claude", MODEL), None);
        assert_eq!(strata_model_for(&entries, "pi", "llama.cpp/other"), None);
        assert_eq!(strata_model_for(&entries, "pi", ""), None);
    }

    #[test]
    fn the_answer_decides_readiness() {
        let entry = entry();

        let judge = |answer: ServerAnswer| entry.judge(&answer);

        assert_eq!(judge(ServerAnswer::Models(ids(&["other", "qwen4-35b-a3b-gsq-rco-iq3_xxs"]))), Readiness::Serving);
        assert_eq!(judge(ServerAnswer::Models(ids(&["other"]))), Readiness::ServesOther(ids(&["other"])));
        assert_eq!(judge(ServerAnswer::Models(Vec::new())), Readiness::Loading);
        assert_eq!(judge(ServerAnswer::Unready("HTTP 503".to_owned())), Readiness::Loading);
        assert_eq!(judge(ServerAnswer::NotListening), Readiness::Stopped);
    }

    #[test]
    fn ram_below_the_floor_is_refused_naming_both_figures() {
        let entry = entry();

        let refused = entry.check_ram_headroom(11).expect_err("below the floor").to_string();

        assert!(refused.contains("11 GiB") && refused.contains("12 GiB") && refused.contains(MODEL), "{refused}");
        assert!(entry.check_ram_headroom(12).is_ok());
    }

    #[test]
    fn malformed_and_repeated_entries_are_refused() {
        let refuse = |entries: &[StrataModel]| validate_entries(entries).expect_err("refused").to_string();

        assert!(validate_entries(&[entry()]).is_ok());
        assert!(refuse(&[StrataModel { model: "no-provider".to_owned(), ..entry() }]).contains("<provider>/<id>"));
        assert!(refuse(&[StrataModel { model: "llama.cpp/".to_owned(), ..entry() }]).contains("<provider>/<id>"));
        assert!(refuse(&[StrataModel { serve: Vec::new(), ..entry() }]).contains("serve"));
        assert!(refuse(&[StrataModel { serve: ids(&[" "]), ..entry() }]).contains("serve"));
        assert!(refuse(&[StrataModel { base_url: String::new(), ..entry() }]).contains("base_url"));
        assert!(refuse(&[StrataModel { ready_timeout_secs: 0, ..entry() }]).contains("ready_timeout_secs"));
        assert!(refuse(&[StrataModel { min_free_ram_gib: 0, ..entry() }]).contains("min_free_ram_gib"));
        assert!(refuse(&[StrataModel { stop: Some(Vec::new()), ..entry() }]).contains("stop"));
        assert!(refuse(&[StrataModel { stop: Some(ids(&[""])), ..entry() }]).contains("stop"));
    }

    #[test]
    fn a_model_listed_twice_does_not_load() {
        // Setup
        let twice = format!("[strata.\"{MODEL}\"]\nserve = [\"a\"]\n[strata.\"{MODEL}\"]\nserve = [\"b\"]\n");

        // Execute
        let refused = DaemonConfig::parse(&twice).expect_err("duplicate key").to_string();

        // Assert
        assert!(refused.contains("duplicate key"), "{refused}");
    }
}
