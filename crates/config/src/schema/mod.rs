//! The JSON schemas of the machine config, the project manifest, and an archon's own file, generated from the types that parse them, and the
//! lookups and reference text that `egregore config explain` and the documentation read from them.

mod effective;
#[cfg(test)]
mod tests;

pub use effective::{
    ArchonPool, Field, Setting, Source, archon_fields, archon_pool, checkout_fields, effective, fields, layered_fields,
    pools,
};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use schemars::generate::SchemaSettings;
use serde_json::Value;

use crate::config::manifest_schema;
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;
use crate::migration::ConfigFile;
use crate::persistent::ArchonFields;

/// Returns the JSON schema of `file`, with every subschema inlined so each key's description sits under the key.
#[must_use]
pub fn schema(file: ConfigFile) -> Value {
    let mut generator =
        SchemaSettings::draft2020_12().with(|settings| settings.inline_subschemas = true).into_generator();
    let schema = match file {
        ConfigFile::Machine => generator.root_schema_for::<DaemonConfig>(),
        ConfigFile::Manifest => manifest_schema(&mut generator),
        ConfigFile::Archon => generator.root_schema_for::<ArchonFields>(),
    };
    schema.to_value()
}

/// What the schema says about one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDoc {
    /// The key as the reference lists it, with `<name>` for a key the file chooses and `[]` for a list entry.
    pub key: String,
    pub description: Option<String>,
    /// The TOML type, such as `integer` or `list of strings`.
    pub kind: String,
    pub default: Option<String>,
    /// The values an enumerated key accepts, each with its description when it has one.
    pub allowed: Vec<(String, Option<String>)>,
    /// Whether the key is an `Option` in the type that parses it, so leaving it out means "not set" rather than "the
    /// default".
    pub nullable: bool,
}

impl KeyDoc {
    /// Returns whether no key of `docs` sits under this one, so a file gives it a value rather than a table of keys.
    #[must_use]
    pub fn is_leaf<'a>(&self, docs: impl IntoIterator<Item = &'a Self>) -> bool {
        let table = format!("{}.", self.key);
        let list = format!("{}[].", self.key);
        !docs.into_iter().any(|other| other.key.starts_with(&table) || other.key.starts_with(&list))
    }
}

/// Returns every key of `file` in schema order, tables before the keys under them. The first call generates the schema.
#[must_use]
pub fn keys(file: ConfigFile) -> &'static [KeyDoc] {
    static MACHINE: LazyLock<Vec<KeyDoc>> = LazyLock::new(|| walked(ConfigFile::Machine));
    static MANIFEST: LazyLock<Vec<KeyDoc>> = LazyLock::new(|| walked(ConfigFile::Manifest));
    static ARCHON: LazyLock<Vec<KeyDoc>> = LazyLock::new(|| walked(ConfigFile::Archon));
    match file {
        ConfigFile::Machine => &MACHINE,
        ConfigFile::Manifest => &MANIFEST,
        ConfigFile::Archon => &ARCHON,
    }
}

/// Returns the [`keys`] of `file` that hold a value rather than a table of keys.
pub(crate) fn leaves(file: ConfigFile) -> &'static [&'static KeyDoc] {
    static MACHINE: LazyLock<Vec<&KeyDoc>> = LazyLock::new(|| without_tables(keys(ConfigFile::Machine)));
    static MANIFEST: LazyLock<Vec<&KeyDoc>> = LazyLock::new(|| without_tables(keys(ConfigFile::Manifest)));
    static ARCHON: LazyLock<Vec<&KeyDoc>> = LazyLock::new(|| without_tables(keys(ConfigFile::Archon)));
    match file {
        ConfigFile::Machine => &MACHINE,
        ConfigFile::Manifest => &MANIFEST,
        ConfigFile::Archon => &ARCHON,
    }
}

fn walked(file: ConfigFile) -> Vec<KeyDoc> {
    let mut found = Vec::new();
    walk(&schema(file), "", &mut found);
    found
}

fn without_tables(docs: &[KeyDoc]) -> Vec<&KeyDoc> {
    docs.iter().filter(|doc| doc.is_leaf(docs)).collect()
}

/// Returns the key of `file` that `dotted` names, such as `aeon.watch_minutes` or `projects."acme/app".path`,
/// followed by every key under it, so a table such as `review` or `projects."acme/app"` lists its keys. A segment
/// matches `<name>` when the file chooses that key, and a list such as `role_slots[]` matches with or without its
/// `[]`. Returns nothing when no key starts with `dotted`.
#[must_use]
pub fn explain(file: ConfigFile, dotted: &str) -> Vec<KeyDoc> {
    let wanted = segments(dotted);
    keys(file)
        .iter()
        .filter(|doc| {
            let listed = segments(&doc.key);
            listed.len() >= wanted.len() && listed.iter().zip(&wanted).all(|(listed, wanted)| matches(listed, wanted))
        })
        .cloned()
        .collect()
}

/// Matches one segment of a dotted key. A `pattern` of `<name>` matches any `segment`.
fn matches(pattern: &str, segment: &str) -> bool {
    let without_list = |part: &str| part.strip_suffix("[]").unwrap_or(part).to_owned();
    pattern == NAME || without_list(pattern) == without_list(segment)
}

/// Returns whether `concrete`, a setting's key such as `projects."acme/app".path`, is one that `wanted` names, as
/// [`explain`] reads it.
#[must_use]
pub fn names(wanted: &str, concrete: &str) -> bool {
    let (wanted, concrete) = (segments(wanted), segments(concrete));
    let unlisted = |segment: &str| segment.split('[').next().unwrap_or(segment).to_owned();
    concrete.len() >= wanted.len()
        && concrete.iter().zip(&wanted).all(|(concrete, wanted)| matches(&unlisted(wanted), &unlisted(concrete)))
}

/// Returns the reference table of `file`'s keys, as the generated section of its documentation note holds it.
#[must_use]
pub fn reference(file: ConfigFile) -> String {
    let mut table = String::from("| Key | Type | Default | Description |\n|---|---|---|---|\n");
    for doc in keys(file) {
        let default = doc.default.as_ref().map_or_else(String::new, |default| format!("`{default}`"));
        let mut description = doc.description.as_deref().unwrap_or_default().replace('\n', " ");
        if !doc.allowed.is_empty() {
            let allowed: Vec<String> = doc.allowed.iter().map(|(value, _)| format!("`{value}`")).collect();
            description.push_str(&format!(" Allowed: {}.", allowed.join(", ")));
        }
        table.push_str(&format!("| `{}` | {} | {default} | {} |\n", doc.key, doc.kind, description.trim()));
    }
    table
}

/// Returns the URL of `file`'s committed schema on `main`, which a `#:schema` line points editors at.
#[must_use]
pub fn url(file: ConfigFile) -> String {
    format!("https://raw.githubusercontent.com/xarillian/egregore/main/schemas/{}.schema.json", file_stem(file))
}

/// Returns the name `file`'s schema and reference go by: `machine`, `manifest`, or `archon`.
#[must_use]
pub const fn file_stem(file: ConfigFile) -> &'static str {
    match file {
        ConfigFile::Machine => "machine",
        ConfigFile::Manifest => "manifest",
        ConfigFile::Archon => "archon",
    }
}

/// A file generated from the config types, with the content it should hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub path: PathBuf,
    pub content: String,
}

/// Returns the committed schema of each config file in the checkout at `root`, and the documentation notes with a
/// generated reference. A note keeps its text outside the reference. The keys of an archon's own file are in the
/// machine config's reference, under `archons.<name>`.
///
/// # Errors
///
/// Returns [`Error::Config`] if a schema does not serialize, or if a note cannot be read or lacks a reference marker.
pub fn generated_files(root: &Path) -> Result<Vec<GeneratedFile>> {
    let schema = |file| -> Result<GeneratedFile> {
        let path = root.join("schemas").join(format!("{}.schema.json", file_stem(file)));
        Ok(GeneratedFile { path, content: pretty(file)? })
    };
    Ok(vec![
        schema(ConfigFile::Machine)?,
        generated_note(root, ConfigFile::Machine, "Machine config.md")?,
        schema(ConfigFile::Manifest)?,
        generated_note(root, ConfigFile::Manifest, "Project manifest.md")?,
        schema(ConfigFile::Archon)?,
    ])
}

fn generated_note(root: &Path, file: ConfigFile, name: &str) -> Result<GeneratedFile> {
    let path = root.join("docs/wiki/Configuration").join(name);
    let note =
        fs::read_to_string(&path).map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))?;
    let content = with_reference(&note, &reference(file))
        .ok_or_else(|| Error::Config(format!("{} lacks `{REFERENCE_START}` or `{REFERENCE_END}`", path.display())))?;
    Ok(GeneratedFile { path, content })
}

/// Returns the note's text with its generated section replaced by `generated`.
fn with_reference(note: &str, generated: &str) -> Option<String> {
    let start = note.find(REFERENCE_START)? + REFERENCE_START.len();
    let end = note.find(REFERENCE_END)?;
    Some(format!("{}\n\n{generated}\n{}", note.get(..start)?, note.get(end..)?))
}

/// Marks where the generated reference starts in a documentation note.
pub const REFERENCE_START: &str = "<!-- Generated from the schema by `cargo xtask schemas`. -->";

/// Marks where the generated reference ends in a documentation note.
pub const REFERENCE_END: &str = "<!-- End of the generated reference. -->";

/// Stands for a key the file chooses, such as a repository under `[projects]`.
const NAME: &str = "<name>";

fn walk(schema: &Value, prefix: &str, found: &mut Vec<KeyDoc>) {
    let schema = without_null(schema);
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            let key = join(prefix, name);
            found.push(describe(&key, property));
            walk(property, &key, found);
        }
    }
    if let Some(entry) = schema.get("additionalProperties").filter(|entry| entry.is_object()) {
        let entry = without_null(entry);
        if entry.get("properties").is_some() {
            walk(entry, &join(prefix, NAME), found);
        }
    }
    if let Some(item) = schema.get("items").filter(|item| item.get("properties").is_some()) {
        walk(item, &format!("{prefix}[]"), found);
    }
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_owned() } else { format!("{prefix}.{name}") }
}

/// Returns the schema an optional key wraps, dropping the `null` that `Option` adds.
fn without_null(schema: &Value) -> &Value {
    let variants = schema.get("anyOf").or_else(|| schema.get("oneOf")).and_then(Value::as_array);
    let Some(variants) = variants else {
        return schema;
    };
    let not_null: Vec<&Value> =
        variants.iter().filter(|variant| variant.get("type") != Some(&Value::from("null"))).collect();
    match not_null.as_slice() {
        [only] if not_null.len() < variants.len() => only,
        _ => schema,
    }
}

fn describe(key: &str, property: &Value) -> KeyDoc {
    let inner = without_null(property);
    let description =
        property.get("description").or_else(|| inner.get("description")).and_then(Value::as_str).map(one_line);
    KeyDoc {
        key: key.to_owned(),
        description,
        kind: kind(inner),
        default: property.get("default").or_else(|| inner.get("default")).map(Value::to_string),
        allowed: allowed(inner),
        nullable: !std::ptr::eq(inner, property) || allows_null(property),
    }
}

fn allows_null(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_array).is_some_and(|names| names.contains(&Value::from("null")))
}

fn kind(schema: &Value) -> String {
    if let Some(items) = schema.get("items") {
        return format!("list of {}", plural(&kind(without_null(items))));
    }
    if let Some(entry) = schema.get("additionalProperties").filter(|entry| entry.is_object())
        && schema.get("properties").is_none()
    {
        let entry = without_null(entry);
        return if entry.get("properties").is_some() {
            "table of tables".to_owned()
        } else {
            format!("table of {}", plural(&kind(entry)))
        };
    }
    if !allowed(schema).is_empty() {
        return "string".to_owned();
    }
    match schema.get("type") {
        Some(Value::String(name)) => toml_type(name).to_owned(),
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| *name != "null")
            .map(toml_type)
            .collect::<Vec<&str>>()
            .join(" or "),
        _ => "any".to_owned(),
    }
}

fn toml_type(json: &str) -> &str {
    match json {
        "object" => "table",
        "array" => "list",
        "number" => "float",
        other => other,
    }
}

fn plural(kind: &str) -> String {
    match kind {
        "table of tables" => "tables of tables".to_owned(),
        other => format!("{other}s"),
    }
}

fn allowed(schema: &Value) -> Vec<(String, Option<String>)> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values.iter().filter_map(Value::as_str).map(|value| (value.to_owned(), None)).collect();
    }
    let variants = schema.get("oneOf").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    variants
        .iter()
        .flat_map(|variant| {
            let description = variant.get("description").and_then(Value::as_str).map(one_line);
            let values: Vec<&Value> = match (variant.get("const"), variant.get("enum").and_then(Value::as_array)) {
                (Some(value), _) => vec![value],
                (None, Some(values)) => values.iter().collect(),
                (None, None) => Vec::new(),
            };
            values.into_iter().filter_map(Value::as_str).map(move |value| (value.to_owned(), description.clone()))
        })
        .collect()
}

/// Splits a dotted key into its segments, keeping a quoted segment such as `"acme/app"` whole.
fn segments(dotted: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in dotted.chars() {
        match character {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    parts.push(current);
    parts
}

/// Returns the schema of `file` as the committed `schemas/<file>.schema.json` holds it.
///
/// # Errors
///
/// Returns [`Error::Config`] if the schema does not serialize.
pub fn pretty(file: ConfigFile) -> Result<String> {
    let mut value = schema(file);
    if let Some(object) = value.as_object_mut() {
        object.insert("title".to_owned(), Value::from(title(file)));
    }
    let mut text = serde_json::to_string_pretty(&value)
        .map_err(|err| Error::Config(format!("cannot serialize the schema: {err}")))?;
    text.push('\n');
    Ok(text)
}

fn title(file: ConfigFile) -> &'static str {
    match file {
        ConfigFile::Machine => "egregore machine config",
        ConfigFile::Manifest => "egregore project manifest",
        ConfigFile::Archon => "egregore archon",
    }
}

/// Joins a doc comment's wrapped lines, so a description reads as one line in a table row or a terminal.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
