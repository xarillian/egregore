//! What each `{{placeholder}}` stands for: a description of the ones that egregore fills in, and the text of the ones that
//! a person adds.
//!
//! Both are messages in the [Fluent](https://projectfluent.org) format. A message of egregore's has only attributes that
//! describe it, and one of a person's has the text that goes in its place.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use fluent_bundle::{FluentBundle, FluentResource};
use fluent_syntax::ast::{Entry, Expression, Identifier, InlineExpression, Message, Pattern, PatternElement, Resource};
use fluent_syntax::parser::{self, ParserError};
use fluent_syntax::serializer::serialize;

use crate::error::{Error, Result};
use crate::template::fill;

const SHIPPED: &str = include_str!("../locales/en-US/placeholders.ftl");

/// The attribute that describes a placeholder of a prompt.
const MEANING: &str = "meaning";

/// The file of a person's placeholders, in the folder of their templates.
const FILE: &str = "placeholders.ftl";

/// The path from the repository root of a project's own placeholders.
pub(crate) const PROJECT_FILE: &str = ".agents/templates/placeholders.ftl";

/// Each placeholder that egregore fills in, with its descriptions by attribute. A test checks that the file parses.
static MEANINGS: LazyLock<BTreeMap<&'static str, BTreeMap<&'static str, String>>> = LazyLock::new(|| {
    let (Ok(shipped) | Err((shipped, _))) = parser::parse(SHIPPED);
    messages(&shipped)
        .map(|message| {
            let described = message.attributes.iter().map(|described| (described.id.name, written(&described.value)));
            (message.id.name, described.collect())
        })
        .collect()
});

/// Returns what stands in place of each placeholder of egregore's prompts, by name.
#[must_use]
pub fn of_prompts() -> BTreeMap<&'static str, &'static str> {
    MEANINGS.iter().filter_map(|(name, described)| Some((*name, described.get(MEANING)?.as_str()))).collect()
}

/// Returns what stands in place of the placeholder `name` in the template called `template`.
#[must_use]
pub fn meaning_in(template: &str, name: &str) -> Option<&'static str> {
    MEANINGS.get(name)?.get(template).map(String::as_str)
}

/// The placeholders that a person added, each with the text that goes in its place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnPlaceholders {
    texts: BTreeMap<String, String>,
}

impl OwnPlaceholders {
    /// Reads the placeholders in `ftl`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `ftl` is not valid Fluent, or holds a placeholder without a text, with the name of one
    /// that egregore fills in, or with `{{` in its text.
    pub fn parse(ftl: &str) -> Result<Self> {
        let resource = FluentResource::try_new(ftl.to_owned()).map_err(|(_, errors)| invalid(ftl, errors.first()))?;
        let names: Vec<String> = resource.entries().filter_map(name_of).map(str::to_owned).collect();
        let mut bundle = FluentBundle::default();
        // Fluent puts invisible characters around each reference, for text that mixes directions.
        bundle.set_use_isolating(false);
        if bundle.add_resource(resource).is_err() {
            return Err(Error::Config("the placeholders file has two entries with the same name".to_owned()));
        }
        let texts = names.into_iter().map(|name| Ok((name.clone(), text_of(&bundle, &name)?)));
        Ok(Self { texts: texts.collect::<Result<_>>()? })
    }

    /// Returns these placeholders with those of `nearer` on top.
    #[must_use]
    pub fn under(mut self, nearer: Self) -> Self {
        self.texts.extend(nearer.texts);
        self
    }

    /// Returns each name with its text, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.texts.iter().map(|(name, text)| (name.as_str(), text.as_str()))
    }

    /// Returns `template` with each of these placeholders filled in, and every other one as written.
    #[must_use]
    pub fn fill(&self, template: &str) -> String {
        fill(template, &self.iter().collect::<Vec<_>>())
    }
}

/// Returns the machine's file of placeholders, in the folder of its templates.
pub(crate) fn machine_file(templates_dir: &Path) -> PathBuf {
    templates_dir.join(FILE)
}

/// Returns the placeholders file `ftl` with `text` in place of the placeholder `name`, or without that placeholder when
/// `text` is `None`. The other entries and every comment stay.
///
/// # Errors
///
/// Returns [`Error::Config`] when `ftl` is not valid Fluent or `name` cannot name a placeholder.
pub(crate) fn with_placeholder(ftl: &str, name: &str, text: Option<&str>) -> Result<String> {
    let mut resource: Resource<String> =
        parser::parse(ftl.to_owned()).map_err(|(_, errors)| invalid(ftl, errors.first()))?;
    let at = resource.body.iter().position(|entry| matches!(entry, Entry::Message(held) if held.id.name == name));
    match (at, text) {
        (Some(at), None) => drop(resource.body.remove(at)),
        (None, None) => {}
        (_, Some(text)) => {
            check_name(name)?;
            let value = Some(pattern(text));
            if let Some(Entry::Message(held)) = at.and_then(|at| resource.body.get_mut(at)) {
                held.value = value;
            } else {
                let id = Identifier { name: name.to_owned() };
                resource.body.push(Entry::Message(Message { id, value, attributes: Vec::new(), comment: None }));
            }
        }
    }
    Ok(serialize(&resource))
}

/// Refuses a name that Fluent cannot hold, or that egregore fills in itself.
fn check_name(name: &str) -> Result<()> {
    let mut characters = name.chars();
    let is_valid = characters.next().is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|rest| rest.is_ascii_alphanumeric() || matches!(rest, '-' | '_'));
    if !is_valid {
        return Err(Error::Config(format!(
            "`{name}` cannot name a placeholder: start with a letter, and use only letters, digits, `-`, and `_`"
        )));
    }
    if MEANINGS.contains_key(name) {
        return Err(Error::Config(format!("egregore fills in `{{{{{name}}}}}` itself, so pick another name")));
    }
    Ok(())
}

fn text_of(bundle: &FluentBundle<FluentResource>, name: &str) -> Result<String> {
    check_name(name)?;
    let value = bundle.get_message(name).and_then(|message| message.value());
    let value = value.ok_or_else(|| Error::Config(format!("the placeholder `{name}` has no text")))?;
    let mut errors = Vec::new();
    let text = bundle.format_pattern(value, None, &mut errors).into_owned();
    if let Some(error) = errors.first() {
        return Err(Error::Config(format!("the text of the placeholder `{name}` cannot be worked out: {error}")));
    }
    // A text is never read for placeholders, so one in it would reach the reader as written.
    if text.contains("{{") {
        return Err(Error::Config(format!(
            "the text of the placeholder `{name}` holds `{{{{`, and egregore fills in no placeholder inside another"
        )));
    }
    Ok(text)
}

fn messages<S>(resource: &Resource<S>) -> impl Iterator<Item = &Message<S>> {
    resource.body.iter().filter_map(|entry| match entry {
        Entry::Message(message) => Some(message),
        Entry::Term(_)
        | Entry::Comment(_)
        | Entry::GroupComment(_)
        | Entry::ResourceComment(_)
        | Entry::Junk { .. } => None,
    })
}

fn name_of<'a>(entry: &Entry<&'a str>) -> Option<&'a str> {
    if let Entry::Message(message) = entry { Some(message.id.name) } else { None }
}

/// Returns the text of a pattern that refers to nothing else.
fn written(pattern: &Pattern<&str>) -> String {
    let text = |element: &PatternElement<&str>| match element {
        PatternElement::TextElement { value } => (*value).to_owned(),
        PatternElement::Placeable { .. } => String::new(),
    };
    pattern.elements.iter().map(text).collect()
}

/// Returns the pattern that gives `text` back, without the blank space around it.
fn pattern(text: &str) -> Pattern<String> {
    let mut elements = Vec::new();
    for (index, line) in text.trim().lines().enumerate() {
        if index > 0 {
            elements.push(PatternElement::TextElement { value: "\n".to_owned() });
        }
        let mut plain = String::new();
        for (at, character) in line.char_indices() {
            // Fluent reads a brace anywhere, and these others at the start of a line, as its own syntax.
            if matches!(character, '{' | '}') || at == 0 && matches!(character, ' ' | '[' | '*' | '.') {
                push_text(&mut elements, std::mem::take(&mut plain));
                elements.push(literal(character));
            } else {
                plain.push(character);
            }
        }
        push_text(&mut elements, plain);
    }
    if elements.is_empty() {
        elements.push(PatternElement::Placeable { expression: string(String::new()) });
    }
    Pattern { elements }
}

fn push_text(elements: &mut Vec<PatternElement<String>>, value: String) {
    if !value.is_empty() {
        elements.push(PatternElement::TextElement { value });
    }
}

fn literal(character: char) -> PatternElement<String> {
    PatternElement::Placeable { expression: string(character.to_string()) }
}

const fn string(value: String) -> Expression<String> {
    Expression::Inline(InlineExpression::StringLiteral { value })
}

fn invalid(ftl: &str, error: Option<&ParserError>) -> Error {
    let reason = error.map_or_else(String::new, |error| {
        let line = ftl.bytes().take(error.pos.start).filter(|byte| *byte == b'\n').count().saturating_add(1);
        format!(" on line {line}: {error}")
    });
    Error::Config(format!("the placeholders file is not valid Fluent{reason}"))
}

#[cfg(test)]
mod tests;
