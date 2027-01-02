//! Reads an Antigravity hooks file under the rules that an `agy` session applies to it. A session that finds one mistake
//! refuses the whole file and runs none of its hooks, egregore's own included.
//!
//! The rules are those of `agy` 1.6.6. `agy --print /hooks` cannot stand in for them, since it lists the hooks of a file
//! that a session refuses.

use std::path::Path;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use egregore_contracts::error::{Error, Result};

use super::read_json_object;

/// Events whose handlers sit in groups, each with a `matcher` for the tools it watches.
const TOOL_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];
/// Events that list their handlers directly.
const UNGROUPED_EVENTS: [&str; 4] = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
/// Models that a `prompt` handler can name.
const PROMPT_MODELS: [&str; 4] = ["inherit", "flash", "pro", "flash_lite"];

/// What is wrong with a hooks file and where, worded to follow the name of the hook that holds it.
type Checked<T = ()> = std::result::Result<T, String>;

/// Returns the named hooks of the file at `path`, or none when the file is absent.
///
/// # Errors
///
/// Returns [`Error::Config`] when an `agy` session would refuse the file. The message names the file, the hook, the
/// event, and the first mistake.
pub fn read_antigravity_hooks(path: &Path) -> Result<Map<String, Value>> {
    let hooks = read_json_object(path)?;
    check_hooks(&hooks).map_err(|mistake| Error::Config(format!("agy refuses {}: {mistake}", path.display())))?;
    Ok(hooks)
}

fn check_hooks(hooks: &Map<String, Value>) -> Checked {
    hooks.iter().try_for_each(|(name, hook)| check_named_hook(hook).map_err(|mistake| format!("`{name}` {mistake}")))
}

fn check_named_hook(hook: &Value) -> Checked {
    let fields = fields_of(hook).ok_or("is not an object")?;
    for (key, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
        if key.eq_ignore_ascii_case("enabled") && !value.is_boolean() {
            return Err(format!("holds `{key}` that is not true or false"));
        }
        if names_one_of(key, &UNGROUPED_EVENTS) {
            check_list(value, key, check_ungrouped_handler)?;
        }
        if names_one_of(key, &TOOL_EVENTS) {
            check_list(value, key, check_group)?;
        }
    }
    Ok(())
}

fn names_one_of(key: &str, names: &[&str]) -> bool {
    names.iter().any(|name| key.eq_ignore_ascii_case(name))
}

/// Checks each entry of the list `value` with `check_entry`, which takes the entry and its place, such as `Stop[0]`.
fn check_list(value: &Value, place: &str, check_entry: fn(&Value, &str) -> Checked) -> Checked {
    let Value::Array(entries) = value else {
        return Err(format!("holds {place} that is not a list"));
    };
    entries.iter().enumerate().try_for_each(|(index, entry)| check_entry(entry, &format!("{place}[{index}]")))
}

fn check_group(group: &Value, place: &str) -> Checked {
    let fields = fields_of(group).ok_or_else(|| format!("holds a group at {place} that is not an object"))?;
    text_field(fields, "matcher", place)?;
    for handlers in fields_named(fields, "hooks") {
        check_list(handlers, &format!("{place}.hooks"), check_handler)?;
    }
    Ok(())
}

fn check_ungrouped_handler(handler: &Value, place: &str) -> Checked {
    if handler.as_object().is_some_and(is_group) {
        return Err(format!(
            "holds a group at {place}, and agy groups only the handlers of PreToolUse and PostToolUse"
        ));
    }
    check_handler(handler, place)
}

/// Returns whether `fields` are those of a group. A handler can hold `hooks` too, which `agy` ignores.
fn is_group(fields: &Map<String, Value>) -> bool {
    let holds = |name| fields_named(fields, name).next().is_some();
    holds("hooks") && !holds("command") && !holds("prompt")
}

fn check_handler(handler: &Value, place: &str) -> Checked {
    let fields = fields_of(handler).ok_or_else(|| format!("holds a handler at {place} that is not an object"))?;
    let kind = text_field(fields, "type", place)?;
    let command = text_field(fields, "command", place)?;
    let prompt = text_field(fields, "prompt", place)?;
    let model = text_field(fields, "model", place)?;
    check_timeout(fields, place)?;
    match kind {
        "" | "command" => {
            require("command", command, place)?;
            refuse_beside("command", "prompt", prompt, place)?;
            refuse_beside("command", "model", model, place)
        }
        "prompt" => {
            require("prompt", prompt, place)?;
            refuse_beside("prompt", "command", command, place)?;
            check_model(model, place)
        }
        other => {
            Err(format!("holds a handler of type `{other}` at {place}, and agy takes only `command` and `prompt`"))
        }
    }
}

/// Checks that a handler of type `kind` sets the field of the same name.
fn require(kind: &str, text: &str, place: &str) -> Checked {
    if text.is_empty() { Err(format!("holds a {kind} handler at {place} without a `{kind}`")) } else { Ok(()) }
}

fn refuse_beside(kind: &str, name: &str, text: &str, place: &str) -> Checked {
    if text.is_empty() { Ok(()) } else { Err(format!("holds a {kind} handler at {place} that also sets `{name}`")) }
}

fn check_model(model: &str, place: &str) -> Checked {
    if model.is_empty() || PROMPT_MODELS.contains(&model) {
        return Ok(());
    }
    Err(format!("holds the model `{model}` at {place}, and agy takes only {}", PROMPT_MODELS.join(", ")))
}

fn check_timeout(fields: &Map<String, Value>, place: &str) -> Checked {
    let fits = |timeout: &Value| timeout.as_i64().is_some_and(|seconds| i32::try_from(seconds).is_ok());
    if fields_named(fields, "timeout").all(fits) {
        return Ok(());
    }
    Err(format!("holds a timeout at {place} that is not a whole number of seconds of at most {}", i32::MAX))
}

/// Returns the fields of an object, or `None` for any other type. A `null` counts as an object without fields.
fn fields_of(value: &Value) -> Option<&Map<String, Value>> {
    static NO_FIELDS: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);
    if value.is_null() { Some(&NO_FIELDS) } else { value.as_object() }
}

/// Returns the text of the field `name`, or an empty string when it is absent, as `agy` reads it. Checks every
/// case-insensitive occurrence so an invalid duplicate is never hidden behind a valid sibling.
fn text_field<'a>(fields: &'a Map<String, Value>, name: &str, place: &str) -> Checked<&'a str> {
    let mut found = "";
    for value in fields_named(fields, name) {
        let Some(text) = value.as_str() else {
            return Err(format!("holds `{name}` at {place} that is not a string"));
        };
        if !text.is_empty() {
            found = text;
        }
    }
    Ok(found)
}

/// Returns every non-null value matching `name` without regard to ASCII case.
fn fields_named<'a, 'b>(
    fields: &'a Map<String, Value>,
    name: &'b str,
) -> impl Iterator<Item = &'a Value> + use<'a, 'b> {
    fields.iter().filter(move |(key, value)| key.eq_ignore_ascii_case(name) && !value.is_null()).map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Map, Value, json};

    use super::check_hooks;
    use crate::environment::merge_into;

    fn object(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    /// Returns a hooks file whose hook `lint` runs `handler` on `Stop`.
    fn on_stop(handler: &Value) -> Value {
        json!({"lint": {"Stop": [handler]}})
    }

    #[test]
    fn a_file_that_a_session_refuses_is_refused_with_the_place_and_the_mistake() {
        // Setup
        let handler = json!({"command": "x"});
        let cases = [
            (json!({"lint": []}), "`lint` is not an object"),
            (json!({"lint": {"enabled": "yes"}}), "`enabled` that is not true or false"),
            (json!({"lint": {"Enabled": 1}}), "`Enabled` that is not true or false"),
            (json!({"lint": {"SessionStart": {}}}), "SessionStart that is not a list"),
            (json!({"lint": {"PreInvocation": "x"}}), "PreInvocation that is not a list"),
            (json!({"lint": {"PostInvocation": 1}}), "PostInvocation that is not a list"),
            (json!({"lint": {"stop": "x"}}), "stop that is not a list"),
            (json!({"lint": {"enabled": false, "Stop": "x"}}), "Stop that is not a list"),
            (json!({"lint": {"PreToolUse": {}}}), "PreToolUse that is not a list"),
            (json!({"lint": {"PostToolUse": true}}), "PostToolUse that is not a list"),
            (json!({"lint": {"SessionStart": [{"hooks": [handler]}]}}), "a group at SessionStart[0]"),
            (json!({"lint": {"Stop": [handler, {"matcher": "*", "Hooks": []}]}}), "a group at Stop[1]"),
            (json!({"lint": {"PreToolUse": [null, "x"]}}), "a group at PreToolUse[1] that is not an object"),
            (json!({"lint": {"PreToolUse": [{"matcher": 1}]}}), "`matcher` at PreToolUse[0] that is not a string"),
            (json!({"lint": {"PreToolUse": [{"hooks": handler}]}}), "PreToolUse[0].hooks that is not a list"),
            (
                json!({"lint": {"PostToolUse": [{"hooks": [handler, {"command": "x", "timeout": "10"}]}]}}),
                "a timeout at PostToolUse[0].hooks[1] that is not a whole number of seconds",
            ),
            (json!({"lint": {"PreToolUse": [{"hooks": [null]}]}}), "PreToolUse[0].hooks[0] without a `command`"),
            (on_stop(&json!("x")), "a handler at Stop[0] that is not an object"),
            (on_stop(&json!(null)), "at Stop[0] without a `command`"),
            (on_stop(&json!({})), "at Stop[0] without a `command`"),
            (on_stop(&json!({"command": ""})), "at Stop[0] without a `command`"),
            (on_stop(&json!({"type": "http", "command": "x"})), "type `http` at Stop[0]"),
            (on_stop(&json!({"type": "Command", "command": "x"})), "type `Command` at Stop[0]"),
            (on_stop(&json!({"type": 1, "command": "x"})), "`type` at Stop[0] that is not a string"),
            (on_stop(&json!({"command": ["x"]})), "`command` at Stop[0] that is not a string"),
            (on_stop(&json!({"command": "x", "prompt": 1})), "`prompt` at Stop[0] that is not a string"),
            (on_stop(&json!({"command": "x", "model": 1})), "`model` at Stop[0] that is not a string"),
            (on_stop(&json!({"command": "x", "timeout": 1.5})), "a timeout at Stop[0]"),
            (on_stop(&json!({"command": "x", "timeout": 10.0})), "a timeout at Stop[0]"),
            (on_stop(&json!({"command": "x", "timeout": 3_000_000_000_u32})), "a timeout at Stop[0]"),
            (on_stop(&json!({"command": "x", "prompt": "y"})), "at Stop[0] that also sets `prompt`"),
            (on_stop(&json!({"command": "x", "model": "pro"})), "at Stop[0] that also sets `model`"),
            (on_stop(&json!({"type": "prompt"})), "at Stop[0] without a `prompt`"),
            (on_stop(&json!({"type": "prompt", "prompt": "y", "command": "x"})), "also sets `command`"),
            (on_stop(&json!({"type": "prompt", "prompt": "y", "model": "opus"})), "the model `opus` at Stop[0]"),
            (on_stop(&json!({"Command": "x", "command": 123})), "`command` at Stop[0] that is not a string"),
            (on_stop(&json!({"command": "x", "Timeout": 10, "timeout": "bad"})), "a timeout at Stop[0]"),
            (json!({"lint": {"PreToolUse": [{"Hooks": [], "hooks": 1}]}}), "PreToolUse[0].hooks that is not a list"),
        ];

        for (hooks, mistake) in cases {
            // Execute
            let refused = check_hooks(&object(&hooks)).expect_err(mistake);

            // Assert
            assert!(refused.starts_with("`lint` ") && refused.contains(mistake), "{hooks}: {refused}");
        }
    }

    #[test]
    fn a_file_that_a_session_runs_is_accepted() {
        // Setup
        let handler = json!({"type": "command", "command": "x", "timeout": 10});
        let cases = [
            json!({}),
            json!({"lint": null}),
            json!({"lint": {"enabled": null, "Stop": null, "PreToolUse": null}}),
            json!({"lint": {"enabled": false, "Stop": [handler], "SessionStart": [handler]}}),
            json!({"lint": {"PreInvocation": [handler], "PostInvocation": [handler]}}),
            json!({"lint": {"SessionEnd": {"a": 1}, "description": "mine"}}),
            json!({"lint": {"PreToolUse": [null, {}, {"matcher": null, "hooks": null}, {"description": 1}]}}),
            json!({"lint": {"PostToolUse": [{"matcher": "run_command", "hooks": [handler]}]}}),
            json!({"lint": {"PreToolUse": [{"matcher": "(", "hooks": [handler]}]}}),
            json!({"lint": {"PreToolUse": [handler]}}),
            on_stop(&json!({"command": "x"})),
            on_stop(&json!({"type": "", "command": " "})),
            on_stop(&json!({"type": null, "command": "x", "prompt": null, "model": null, "timeout": null})),
            on_stop(&json!({"Command": "x", "prompt": "", "model": ""})),
            on_stop(&json!({"command": "x", "hooks": [1], "description": 1})),
            on_stop(&json!({"command": "x", "timeout": -5})),
            on_stop(&json!({"command": "x", "timeout": i32::MAX})),
            on_stop(&json!({"type": "prompt", "prompt": "y"})),
            on_stop(&json!({"type": "prompt", "prompt": "y", "model": "inherit"})),
            on_stop(&json!({"type": "prompt", "prompt": "y", "model": "flash"})),
            on_stop(&json!({"type": "prompt", "prompt": "y", "model": "pro"})),
            on_stop(&json!({"type": "prompt", "prompt": "y", "model": "flash_lite"})),
        ];

        for hooks in cases {
            // Execute
            let checked = check_hooks(&object(&hooks));

            // Assert
            assert_eq!(checked, Ok(()), "{hooks}");
        }
    }

    fn accepted_handler() -> impl Strategy<Value = Value> {
        let timeout = prop_oneof![Just(Value::Null), any::<i32>().prop_map(Value::from)];
        let runs = prop_oneof![
            Just(json!({"command": "x"})),
            Just(json!({"type": "command", "command": "x", "hooks": 1})),
            Just(json!({"type": "prompt", "prompt": "y", "model": "pro"})),
        ];
        (runs, timeout).prop_map(|(mut handler, timeout)| {
            handler["timeout"] = timeout;
            handler
        })
    }

    fn list_or_null(entry: impl Strategy<Value = Value> + 'static) -> impl Strategy<Value = Value> {
        prop_oneof![Just(Value::Null), prop::collection::vec(entry, 0..3).prop_map(Value::from)]
    }

    fn accepted_group() -> impl Strategy<Value = Value> {
        let matcher = prop_oneof![Just(Value::Null), Just(json!("*"))];
        let group = (matcher, list_or_null(accepted_handler()))
            .prop_map(|(matcher, hooks)| json!({"matcher": matcher, "hooks": hooks}));
        prop_oneof![Just(Value::Null), group]
    }

    fn accepted_named_hook() -> impl Strategy<Value = Value> {
        let enabled = prop_oneof![Just(Value::Null), any::<bool>().prop_map(Value::from)];
        let unknown = prop_oneof![Just(json!(1)), Just(json!([1])), Just(json!({"a": 1}))];
        let stop = prop::sample::select(vec!["Stop", "stop"]);
        let hook = (enabled, stop, list_or_null(accepted_handler()), list_or_null(accepted_group()), unknown).prop_map(
            |(enabled, stop, handlers, groups, unknown)| {
                json!({"enabled": enabled, stop: handlers, "PreToolUse": groups, "description": unknown})
            },
        );
        prop_oneof![Just(Value::Null), hook]
    }

    fn accepted_file() -> impl Strategy<Value = Map<String, Value>> {
        let name = prop::sample::select(vec!["lint", "memory"]).prop_map(str::to_owned);
        prop::collection::btree_map(name, accepted_named_hook(), 0..3).prop_map(|hooks| hooks.into_iter().collect())
    }

    proptest! {
        #[test]
        fn two_accepted_files_merge_into_an_accepted_one(users in accepted_file(), roles in accepted_file()) {
            // Setup
            prop_assert_eq!(check_hooks(&users), Ok(()));
            prop_assert_eq!(check_hooks(&roles), Ok(()));
            let mut merged = users;

            // Execute
            merge_into(&mut merged, &roles);

            // Assert
            prop_assert_eq!(check_hooks(&merged), Ok(()));
        }
    }
}
