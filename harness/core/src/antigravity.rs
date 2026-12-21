//! Fields of Antigravity's hook payload that more than one adapter reads.

use serde_json::Value;

/// Returns the directory an Antigravity hook ran in: a non-empty string `cwd`, else the first entry of
/// `workspacePaths` when it is a non-empty string, else `None`, leaving each caller to pick its own default.
#[must_use]
pub fn hook_cwd(payload: &Value) -> Option<&str> {
    non_empty_str(payload.get("cwd"))
        .or_else(|| non_empty_str(payload.get("workspacePaths").and_then(|paths| paths.get(0))))
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::hook_cwd;

    #[test]
    fn a_non_empty_cwd_wins_over_the_workspace_paths() {
        let payload = json!({"cwd": "/work", "workspacePaths": ["/ws"]});

        assert_eq!(hook_cwd(&payload), Some("/work"));
    }

    #[test]
    fn an_empty_or_non_string_cwd_falls_back_to_the_first_workspace_path() {
        let empty = json!({"cwd": "", "workspacePaths": ["/ws", "/other"]});
        let number = json!({"cwd": 7, "workspacePaths": ["/ws"]});

        assert_eq!((hook_cwd(&empty), hook_cwd(&number)), (Some("/ws"), Some("/ws")));
    }

    #[test]
    fn no_usable_cwd_or_workspace_path_is_none() {
        let missing = json!({});
        let blank_workspace = json!({"cwd": "", "workspacePaths": [""]});

        assert_eq!((hook_cwd(&missing), hook_cwd(&blank_workspace)), (None, None));
    }
}
