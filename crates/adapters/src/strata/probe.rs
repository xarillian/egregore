//! Asks a server root which models it serves.

use std::io;
use std::time::Duration;

use egregore_domain::strata::{ServerAnswer, StrataModel};
use serde::Deserialize;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ListedModel>,
}

#[derive(Deserialize)]
struct ListedModel {
    id: String,
}

/// Reads `GET <base_url>/v1/models` for `entry`, telling a closed port apart from a server that is still loading.
#[must_use]
pub fn probe_models(entry: &StrataModel) -> ServerAnswer {
    let agent: ureq::Agent =
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(PROBE_TIMEOUT)).build().into();
    let mut response = match agent.get(entry.models_url()).call() {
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
