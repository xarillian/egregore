//! Registers a Strata model in pi's `models.json`, the file pi reads its custom models from.

use std::path::Path;

use egregore_config::strata::StrataModel;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::files::write_through_links;
use serde_json::{Value, json};

use crate::read_json;

/// What the server says about a model, in the terms pi's llama.cpp provider uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ServedModel {
    pub(super) context_window: u64,
    /// Whether the chat template takes `enable_thinking`, as pi's llama.cpp provider decides it.
    pub(super) reasoning: bool,
}

/// Adds `entry`'s model to the `models.json` at `path`, replacing any model with the same id under its provider and
/// keeping everything else in the file.
pub(super) fn register(path: &Path, entry: &StrataModel, served: ServedModel) -> Result<()> {
    let mut config = read_json(path)?;
    let models = provider_models(&mut config, entry.provider()).ok_or_else(|| malformed(path))?;
    models.retain(|model| model.get("id").and_then(Value::as_str) != Some(entry.served_id()));
    models.push(pi_model(entry, served));
    write_through_links(path, &serde_json::to_string_pretty(&config).map_err(|err| malformed_by(path, &err))?)
}

/// Returns `providers.<provider>.models` in `config`, creating the missing levels, or `None` when one is not the
/// JSON type pi expects.
fn provider_models<'a>(config: &'a mut Value, provider: &str) -> Option<&'a mut Vec<Value>> {
    let providers = config.as_object_mut()?.entry("providers").or_insert_with(|| json!({}));
    let provider = providers.as_object_mut()?.entry(provider).or_insert_with(|| json!({}));
    provider.as_object_mut()?.entry("models").or_insert_with(|| json!([])).as_array_mut()
}

/// Returns the model entry pi's llama.cpp provider would build for a loaded model.
fn pi_model(entry: &StrataModel, served: ServedModel) -> Value {
    let mut model = json!({
        "id": entry.served_id(),
        "name": entry.served_id(),
        "api": "openai-completions",
        "baseUrl": format!("{}/v1", entry.base_url.trim_end_matches('/')),
        "reasoning": served.reasoning,
        "input": ["text"],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": served.context_window,
        "maxTokens": served.context_window,
        "compat": {
            "supportsStore": false,
            "supportsReasoningEffort": false,
            "supportsUsageInStreaming": true,
            "supportsStrictMode": false,
            "maxTokensField": "max_tokens",
        },
    });
    if served.reasoning {
        model["thinkingLevelMap"] =
            json!({ "off": "off", "minimal": null, "low": null, "medium": "medium", "high": null, "xhigh": null });
        model["compat"]["thinkingFormat"] = json!("qwen-chat-template");
    }
    model
}

fn malformed(path: &Path) -> Error {
    Error::Config(format!("{} does not have the providers.<id>.models shape pi reads", path.display()))
}

fn malformed_by(path: &Path, err: &serde_json::Error) -> Error {
    Error::Config(format!("{} is not valid JSON: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_config::strata::StrataModel;
    use serde_json::{Value, json};

    use super::{ServedModel, register};

    fn entry() -> StrataModel {
        StrataModel {
            model: "llama.cpp/qwen".to_owned(),
            serve: vec!["strata".to_owned()],
            base_url: "http://127.0.0.1:8080/".to_owned(),
            ready_timeout_secs: 1,
            min_free_ram_gib: 1,
            stop: None,
            idle_stop_minutes: 30,
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-pi-models-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        dir.join("models.json")
    }

    fn read(path: &std::path::Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).expect("written")).expect("json")
    }

    #[test]
    fn a_thinking_model_is_added_with_the_server_context_window() {
        // Setup
        let path = scratch("new");

        // Execute
        register(&path, &entry(), ServedModel { context_window: 262_144, reasoning: true }).expect("registered");

        // Assert
        let model = &read(&path)["providers"]["llama.cpp"]["models"][0];
        assert_eq!(model["id"], "qwen");
        assert_eq!(model["baseUrl"], "http://127.0.0.1:8080/v1");
        assert_eq!(model["contextWindow"], 262_144);
        assert_eq!(model["reasoning"], true);
        assert_eq!(model["compat"]["thinkingFormat"], "qwen-chat-template");
    }

    #[test]
    fn registering_again_replaces_the_model_and_keeps_the_rest_of_the_file() {
        // Setup
        let path = scratch("merge");
        fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        let existing = json!({
            "providers": {
                "ollama": { "baseUrl": "http://localhost:11434/v1", "models": [{ "id": "coder" }] },
                "llama.cpp": { "models": [{ "id": "qwen", "contextWindow": 131_072 }, { "id": "other" }] },
            }
        });
        fs::write(&path, existing.to_string()).expect("seed");

        // Execute
        register(&path, &entry(), ServedModel { context_window: 262_144, reasoning: false }).expect("registered");

        // Assert
        let config = read(&path);
        assert_eq!(config["providers"]["ollama"]["models"][0]["id"], "coder");
        let llama = config["providers"]["llama.cpp"]["models"].as_array().expect("models");
        assert_eq!(llama.iter().filter(|m| m["id"] == "qwen").count(), 1);
        assert!(llama.iter().any(|m| m["id"] == "other"));
        let qwen = llama.iter().find(|m| m["id"] == "qwen").expect("qwen");
        assert_eq!(qwen["contextWindow"], 262_144);
        assert!(qwen.get("thinkingLevelMap").is_none());
    }

    #[test]
    fn a_file_of_the_wrong_shape_is_refused_untouched() {
        // Setup
        let path = scratch("shape");
        fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        fs::write(&path, r#"{"providers": []}"#).expect("seed");

        // Execute
        let refused = register(&path, &entry(), ServedModel { context_window: 1, reasoning: false });

        // Assert
        assert!(refused.is_err());
        assert_eq!(fs::read_to_string(&path).expect("kept"), r#"{"providers": []}"#);
    }
}
