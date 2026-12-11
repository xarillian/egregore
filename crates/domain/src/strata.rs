//! Local Strata servers that serve a `pi` agent's model, configured as `[strata."<model>"]` in the machine config.

use serde::Deserialize;

use crate::daemon::keyed::Keyed;
use crate::error::{Error, Result};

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
}

/// Fields under a `[strata."<model>"]` table.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StrataFields {
    serve: Vec<String>,
    #[serde(default = "default_base_url")]
    base_url: String,
    #[serde(default = "default_ready_timeout_secs")]
    ready_timeout_secs: u64,
    #[serde(default = "default_min_free_ram_gib")]
    min_free_ram_gib: u64,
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

#[cfg(test)]
mod tests {
    use crate::daemon::DaemonConfig;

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
