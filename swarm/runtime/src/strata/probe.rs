//! Asks a server root which models it serves.

use std::io;
use std::time::Duration;

use egregore_config::strata::{ServerAnswer, StrataModel};
use egregore_contracts::error::{Error, Result};
use serde::Deserialize;

use super::pi_models::ServedModel;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ListedModel>,
}

#[derive(Deserialize)]
struct ListedModel {
    id: String,
    max_model_len: Option<u64>,
}

#[derive(Deserialize)]
struct Props {
    chat_template: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(PROBE_TIMEOUT)).build().into()
}

/// Reads `GET <base_url>/v1/models` for `entry`, telling a closed port apart from a server that is still loading.
#[must_use]
pub fn probe_models(entry: &StrataModel) -> ServerAnswer {
    let mut response = match agent().get(entry.models_url()).call() {
        Ok(response) => response,
        Err(ureq::Error::ConnectionFailed) => return ServerAnswer::NotListening,
        Err(ureq::Error::Io(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
            return ServerAnswer::NotListening;
        }
        Err(err) => return ServerAnswer::Unready(err.to_string()),
    };
    let status = response.status();
    if !status.is_success() {
        return ServerAnswer::Unready(format!("HTTP {}", status.as_u16()));
    }
    match response.body_mut().read_json::<ModelList>() {
        Ok(list) => ServerAnswer::Models(list.data.into_iter().map(|model| model.id).collect()),
        Err(err) => ServerAnswer::Unready(format!("unreadable model list: {err}")),
    }
}

/// Reads the context window of `entry`'s model from `/v1/models` and whether its chat template thinks from `/props`.
pub(super) fn served_model(entry: &StrataModel) -> Result<ServedModel> {
    let unreadable = |what: &str, err: &dyn std::fmt::Display| {
        Error::Config(format!("strata {}: cannot read {what} from {}: {err}", entry.model, entry.base_url))
    };
    let list: ModelList = read_json(&entry.models_url()).map_err(|err| unreadable("/v1/models", &err))?;
    let context_window = list
        .data
        .into_iter()
        .find(|model| model.id == entry.served_id())
        .and_then(|model| model.max_model_len)
        .ok_or_else(|| unreadable("/v1/models", &format!("no max_model_len for {}", entry.served_id())))?;
    let props_url = format!("{}/props", entry.base_url.trim_end_matches('/'));
    let props: Props = read_json(&props_url).map_err(|err| unreadable("/props", &err))?;
    let reasoning = props.chat_template.is_some_and(|template| template.contains("enable_thinking"));
    Ok(ServedModel { context_window, reasoning })
}

fn read_json<T: serde::de::DeserializeOwned>(url: &str) -> std::result::Result<T, String> {
    let mut response = agent().get(url).call().map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    response.body_mut().read_json().map_err(|err| err.to_string())
}
