//! The text that the window shows. Each message has an ID and is in the [Fluent](https://projectfluent.org) format, in
//! `defaults/locales/en-US`. The person's `messages.ftl` in the home folder replaces any of them.
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use serde_json::Value;
use std::cell::RefCell;

const SHIPPED: &[(&str, &str)] = &[("config.ftl", include_str!("../defaults/locales/en-US/config.ftl"))];
const FILE: &str = "messages.ftl";

type Bundle = FluentBundle<FluentResource>;

struct Messages {
    shipped: Bundle,
    /// The person's own, or none when their file is absent or invalid.
    own: Bundle,
}

thread_local! {
    static MESSAGES: RefCell<Messages> = RefCell::new(Messages { shipped: shipped(), own: empty() });
}

pub fn path() -> std::path::PathBuf {
    crate::mods::app_dir().join(FILE)
}

/// Writes the shipped messages into the home folder, where a person finds the ID of each.
pub fn install() {
    let dir = crate::mods::app_dir().join("locales/en-US");
    for (name, text) in SHIPPED {
        let file = dir.join(name);
        if std::fs::read_to_string(&file).ok().as_deref() == Some(*text) {
            continue;
        }
        let written = std::fs::create_dir_all(&dir).and_then(|()| crate::persist::write_atomic(&file, text.as_bytes()));
        if let Err(error) = written {
            tracing::warn!("cannot write {}: {error}", file.display());
        }
    }
}

/// Reads the person's messages over the shipped ones. Err: what's wrong with their file.
pub fn load() -> Result<(), String> {
    let read = match std::fs::read_to_string(path()) {
        Ok(text) => MESSAGES.with_borrow(|messages| own(&text, &messages.shipped)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(empty()),
        Err(e) => Err(format!("{FILE}: {e}")),
    };
    let (own, result) = match read {
        Ok(own) => (own, Ok(())),
        Err(error) => (empty(), Err(error)),
    };
    MESSAGES.with_borrow_mut(|messages| messages.own = own);
    result
}

/// Returns the message `id` with the fields of `values` filled in. Err: there is no such message, or a value is missing.
pub fn message(id: &str, values: &Value) -> Result<String, String> {
    let values = arguments(values);
    MESSAGES.with_borrow(|messages| match format(&messages.own, id, &values) {
        Some(Ok(text)) => Ok(text),
        // The person's text can name a value that the window does not give.
        Some(Err(error)) => {
            tracing::warn!("{FILE}: {id}: {error}");
            shipped_message(&messages.shipped, id, &values)
        }
        None => shipped_message(&messages.shipped, id, &values),
    })
}

fn shipped_message(shipped: &Bundle, id: &str, values: &FluentArgs) -> Result<String, String> {
    format(shipped, id, values)
        .unwrap_or_else(|| Err("there is no such message".into()))
        .map_err(|e| format!("{id}: {e}"))
}

fn format(bundle: &Bundle, id: &str, values: &FluentArgs) -> Option<Result<String, String>> {
    let pattern = bundle.get_message(id)?.value()?;
    let mut errors = Vec::new();
    let text = bundle.format_pattern(pattern, Some(values), &mut errors).into_owned();
    Some(errors.first().map_or(Ok(text), |error| Err(error.to_string())))
}

fn arguments(values: &Value) -> FluentArgs<'static> {
    let fields = values.as_object().into_iter().flatten();
    fields
        .map(|(name, value)| {
            let value = match value {
                Value::Number(number) => number.as_f64().map_or(FluentValue::None, FluentValue::from),
                Value::String(text) => text.clone().into(),
                other => other.to_string().into(),
            };
            (name.clone(), value)
        })
        .collect()
}

fn empty() -> Bundle {
    let mut bundle = Bundle::default();
    // Fluent puts invisible characters around each value, for text that mixes directions. They would end up in what a
    // person copies.
    bundle.set_use_isolating(false);
    bundle
}

fn shipped() -> Bundle {
    let mut bundle = empty();
    for (file, text) in SHIPPED {
        if let Err(error) = add(&mut bundle, text) {
            tracing::error!("locales/en-US/{file}: {error}");
        }
    }
    bundle
}

/// Returns the person's messages in `text`. An ID that the window does not have is refused, because it is a typo or the
/// message is gone.
fn own(text: &str, shipped: &Bundle) -> Result<Bundle, String> {
    let mut bundle = empty();
    let ids = add(&mut bundle, text).map_err(|e| format!("{FILE}: {e}"))?;
    match ids.iter().find(|id| !shipped.has_message(id)) {
        Some(id) => Err(format!("{FILE}: egregore has no message `{id}`")),
        None => Ok(bundle),
    }
}

/// Adds the messages in `text` to `bundle`, and returns their IDs.
fn add(bundle: &mut Bundle, text: &str) -> Result<Vec<String>, String> {
    let resource = FluentResource::try_new(text.to_owned()).map_err(|(_, errors)| {
        errors.first().map_or_else(String::new, |error| {
            let line = text.bytes().take(error.pos.start).filter(|byte| *byte == b'\n').count() + 1;
            format!("line {line}: {error}")
        })
    })?;
    let ids = resource
        .entries()
        .filter_map(|entry| match entry {
            fluent_syntax::ast::Entry::Message(message) => Some(message.id.name.to_owned()),
            _ => None,
        })
        .collect();
    bundle.add_resource(resource).map_err(|errors| errors.first().map_or_else(String::new, ToString::to_string))?;
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_shipped_file_is_valid() {
        for (file, text) in SHIPPED {
            assert_eq!(add(&mut empty(), text).err(), None, "{file}");
        }
    }

    #[test]
    fn a_message_takes_its_values_and_counts_in_english() {
        // Execute
        let [one, many] = [1, 4].map(|count| message("config-placeholder-places", &json!({ "count": count })));
        let named = message("config-placeholder-text", &json!({ "name": "team" }));

        // Assert
        assert_eq!([one, many, named], [Ok("1 place".into()), Ok("4 places".into()), Ok("The text of team".into())]);
    }

    #[test]
    fn a_message_without_an_id_or_a_value_that_it_needs_is_an_error() {
        // Execute
        let results = [message("config-nothing", &Value::Null), message("config-placeholder-text", &Value::Null)];

        // Assert
        assert!(results.iter().all(Result::is_err), "{results:?}");
    }

    #[test]
    fn the_persons_messages_replace_the_shipped_ones_and_a_broken_file_replaces_none() {
        // Setup
        let Some(home) = crate::home_of_its_own(
            "messages::tests::the_persons_messages_replace_the_shipped_ones_and_a_broken_file_replaces_none",
        ) else {
            return;
        };
        let read = |text: &str| {
            std::fs::write(home.join(FILE), text).unwrap();
            let loaded = load();
            (loaded, message("config-template-snag", &Value::Null).unwrap())
        };

        // Execute
        let replaced = read("config-template-snag = Papercut\n");
        let missing_value = read("config-template-snag = { $nobody }\n");
        let broken = read("config-template-snag\n");
        let unknown = read("config-template-snagg = Papercut\n");

        // Assert
        assert_eq!(replaced, (Ok(()), "Papercut".into()));
        assert_eq!(missing_value, (Ok(()), "Snag".into()));
        assert!(broken.0.unwrap_err().starts_with("messages.ftl: line 1"));
        assert!(unknown.0.unwrap_err().contains("config-template-snagg"));
        assert_eq!([broken.1, unknown.1], ["Snag", "Snag"]);
    }
}
