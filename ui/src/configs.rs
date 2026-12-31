//! The egregore config: what applies to a space, and every place that holds settings, read again after each change.
use crate::{
    model::SpaceKind,
    mods::{self, Request},
};
use egregore_config::{
    changes::{Change, FileChange, Plan, Refusal, plan},
    environment::baseline_skills,
    machine::DaemonConfig,
    migration::ConfigFile,
    places::{Listing, MachineFiles, Place, Texts, ValueSource, places as read_places},
    prompts::{PLACEHOLDERS, PROMPTS, Reader, SKILLS},
    resolved::{ResolvedConfig, main_checkout, repository_at},
    roles::Role,
    settings::SettingsFile,
    subscription::{CurrentPlaces, Subscription, subscribe, subscribe_to_places},
    templates::{TEMPLATES, Template},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

/// The manifest of a folder's project and the machine config, without the ones that are absent, or why one does not
/// load.
pub type Files = Result<Vec<SettingsFile>, String>;

struct Watched {
    files: Files,
    _subscription: Option<Subscription>,
}

struct WatchedPlaces {
    /// `None` until the first read ends.
    current: Option<CurrentPlaces>,
    _subscription: Option<Subscription>,
}

thread_local! {
    /// What `configPlaces()` returns, while a loaded copy calls it.
    static PLACES: RefCell<Option<WatchedPlaces>> = const { RefCell::new(None) };
    /// What mods read, by folder.
    static WATCHED: RefCell<HashMap<PathBuf, Watched>> = RefCell::new(HashMap::new());
}

/// Returns the folder that decides the config of a space on `machine`.
pub fn folder(machine: Option<&str>, folder: &str) -> Result<PathBuf, String> {
    match machine {
        Some(machine) => Err(format!("This space is on {machine}, and its config can only be read there.")),
        None => Ok(folder.into()),
    }
}

/// Returns the kind of a new space that starts in `folder` on this computer.
pub fn kind(folder: &Path) -> SpaceKind {
    match machine_path().and_then(|machine| ResolvedConfig::resolve(folder, &machine).map_err(|e| e.to_string())) {
        Ok(ResolvedConfig { project: Some(_), .. }) => SpaceKind::EgregoreProject,
        Ok(_) => SpaceKind::Plain,
        Err(error) => {
            tracing::warn!("{}: its egregore config does not load: {error}", folder.display());
            SpaceKind::Plain
        }
    }
}

/// Calls `on_change` on another thread with the config of `folder` over the machine config at `machine`, now and after
/// each change.
fn watch(
    folder: &Path,
    machine: &Path,
    mut on_change: impl FnMut(Files) + Send + 'static,
) -> Result<Subscription, String> {
    subscribe(folder, machine, move |current| on_change(current.and_then(|resolved| settings(&resolved))))
        .map_err(|e| e.to_string())
}

/// Returns the config of `folder` as mods get it. Later changes arrive as [`Request::ConfigChanged`].
pub fn resolved(folder: &Path) -> Value {
    WATCHED.with_borrow_mut(|watched| {
        let current = watched.entry(folder.to_owned()).or_insert_with(|| start(folder));
        to_json(&current.files)
    })
}

/// Keeps what a changed file now says, and returns whether that differs for a mod.
pub fn store(folder: &Path, files: Files) -> bool {
    WATCHED.with_borrow_mut(|watched| {
        watched.get_mut(folder).is_some_and(|current| {
            let changed = current.files != files;
            current.files = files;
            changed
        })
    })
}

/// Stops watching for every folder that `used` refuses.
pub fn retain(used: impl Fn(&Path) -> bool) {
    WATCHED.with_borrow_mut(|watched| watched.retain(|folder, _| used(folder)));
}

/// Returns `error` in the shape [`resolved`] has.
pub fn unavailable(error: &str) -> Value {
    json!({ "manifest": null, "machine": null, "error": error })
}

/// Returns every place that holds settings, as mods get them. The first call starts to read them, and they arrive as
/// [`Request::PlacesChanged`].
pub fn places() -> Value {
    PLACES.with_borrow_mut(|places| {
        let watched = places.get_or_insert_with(start_places);
        match &watched.current {
            Some(Ok(places)) => json!({ "places": places, "error": null }),
            Some(Err(error)) => json!({ "places": [], "error": error }),
            None => no_places(),
        }
    })
}

/// Returns what [`places`] gives before the first read ends.
pub fn no_places() -> Value {
    json!({ "places": [], "error": null })
}

/// Keeps the places that a changed file now gives, and returns whether they differ for a mod.
pub fn store_places(places: CurrentPlaces) -> bool {
    PLACES.with_borrow_mut(|watched| {
        watched.as_mut().is_some_and(|watched| {
            let changed = watched.current.as_ref() != Some(&places);
            watched.current = Some(places);
            changed
        })
    })
}

/// Stops watching for the places. The next call of [`places`] starts again.
pub fn stop_places() {
    PLACES.with_borrow_mut(|places| *places = None);
}

fn start_places() -> WatchedPlaces {
    let on_change = |places| mods::request(Request::PlacesChanged(places));
    let subscribed = machine_files().and_then(|files| subscribe_to_places(files, on_change).map_err(|e| e.to_string()));
    match subscribed {
        Ok(subscription) => WatchedPlaces { current: None, _subscription: Some(subscription) },
        Err(error) => WatchedPlaces { current: Some(Err(error)), _subscription: None },
    }
}

fn machine_files() -> Result<MachineFiles, String> {
    Ok(MachineFiles { config: machine_path()?, home: mods::home() })
}

/// What `previewConfig` and `saveConfig` return.
#[derive(Serialize)]
struct Preview {
    places: Vec<Place>,
    files: Vec<FileChange>,
    refusals: Vec<Refusal>,
}

/// Returns, once a thread of its own has worked it out, what `changes` would do to the config files. Writes nothing.
pub fn preview(changes: Value) -> async_channel::Receiver<Result<Value, String>> {
    on_a_thread(changes, Ok)
}

/// Writes `changes` as [`preview`] shows them, to all of their files or to none. `seen` holds the text of each file as
/// the person saw it.
pub fn save(changes: Value, seen: Value) -> async_channel::Receiver<Result<Value, String>> {
    on_a_thread(changes, move |plan| {
        let seen: BTreeMap<PathBuf, Option<String>> = serde_json::from_value(seen).map_err(|e| e.to_string())?;
        plan.write(&seen).map_err(|e| e.into_reason())?;
        Ok(plan)
    })
}

fn on_a_thread(
    changes: Value,
    finish: impl FnOnce(Plan) -> Result<Plan, String> + Send + 'static,
) -> async_channel::Receiver<Result<Value, String>> {
    let known = PLACES.with_borrow(|places| match places.as_ref().and_then(|places| places.current.as_ref()) {
        Some(Ok(places)) => Some(places.clone()),
        Some(Err(_)) | None => None,
    });
    let (answer, answered) = async_channel::bounded(1);
    std::thread::spawn(move || {
        // The copy that asked is gone when the send fails.
        drop(answer.send_blocking(planned(changes, known, finish)));
    });
    answered
}

fn planned(
    changes: Value,
    known: Option<Vec<Place>>,
    finish: impl FnOnce(Plan) -> Result<Plan, String>,
) -> Result<Value, String> {
    let machine = machine_files()?;
    let changes: Vec<Change> =
        serde_json::from_value(changes).map_err(|_| "a change needs a path, and a key or a text".to_owned())?;
    let known = match known {
        Some(known) => known,
        None => read_places(&machine, &Texts::default(), Listing::Fresh).map_err(|e| e.into_reason())?,
    };
    let plan = finish(plan(&machine, &changes).map_err(|e| e.into_reason())?)?;
    let places = plan.places(&machine, &known).map_err(|e| e.into_reason())?;
    serde_json::to_value(Preview { places, files: plan.files, refusals: plan.refusals }).map_err(|e| e.to_string())
}

/// Returns the canonical main checkout that holds `folder`, which is the `root` of its place.
pub fn checkout(folder: &Path) -> Result<Option<PathBuf>, String> {
    main_checkout(folder).map_err(|e| e.to_string())
}

/// Returns, from a thread of its own, the main checkout that holds `folder` and the name `[projects]` gives it.
pub fn project_at(folder: PathBuf) -> async_channel::Receiver<Result<Value, String>> {
    let (answer, answered) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let found = repository_at(&folder).map_err(|e| e.into_reason());
        // The copy that asked is gone when the send fails.
        drop(answer.send_blocking(found.map(|(root, repo)| json!({ "root": root, "project": repo.to_string() }))));
    });
    answered
}

/// Stands for every archon in the roles that a skill names, because each archon gets the same skills.
const ANY_ARCHON: &str = "archon";

/// Returns every prompt that egregore sends, the skills it gives agents, and what each placeholder stands for.
pub fn prompts() -> Value {
    let sent = PROMPTS.iter().map(|prompt| {
        json!({
            "name": prompt.name(), "source": prompt.source, "reader": reader(prompt.reader), "text": prompt.text,
            "about": prompt.about, "part_of": prompt.part_of, "roles": [],
        })
    });
    let given = SKILLS.iter().filter_map(|(name, about)| {
        let archon = Role::Archon(ANY_ARCHON.to_owned());
        let roles: Vec<&str> = Role::ALL
            .iter()
            .chain([&archon])
            .filter(|role| baseline_skills(role).iter().any(|s| s.name == *name))
            .map(Role::as_str)
            .collect();
        let skill = Role::ALL.iter().flat_map(baseline_skills).find(|skill| skill.name == *name)?;
        let file = skill.files.iter().find(|file| file.path == "SKILL.md").or(skill.files.first())?;
        Some(json!({
            "name": name, "source": format!("skills/{name}/{}", file.path), "reader": "skill", "text": file.content,
            "about": about, "part_of": null, "roles": roles,
        }))
    });
    let placeholders: BTreeMap<&str, &str> = PLACEHOLDERS.iter().copied().collect();
    json!({ "prompts": sent.chain(given).collect::<Vec<_>>(), "placeholders": placeholders, "templates": templates() })
}

/// Returns what each template that a person can edit is filled in with.
fn templates() -> Vec<Value> {
    let placeholders = |template: &Template| -> Vec<Value> {
        let placeholders = template.placeholders().iter();
        placeholders.map(|placeholder| json!({ "name": placeholder.name, "meaning": placeholder.meaning })).collect()
    };
    TEMPLATES
        .iter()
        .map(|t| json!({ "name": t.name(), "text": t.shipped(), "placeholders": placeholders(t) }))
        .collect()
}

/// Returns the group of prompts that `reader` belongs to.
fn reader(reader: Reader) -> &'static str {
    match reader {
        Reader::Roles(roles) if roles.contains(&Role::Aeon) && roles.len() > 1 => "every",
        Reader::Roles(roles) if roles.contains(&Role::Aeon) => "aeon",
        Reader::Roles(roles) if roles.len() > 1 => "issue",
        Reader::Roles(roles) if roles.contains(&Role::Spec) => "spec",
        Reader::Roles(roles) if roles.contains(&Role::Reviewer) => "reviewer",
        Reader::Roles(_) => "implementation",
        Reader::SessionsWithHook(_) => "hook",
        Reader::DecisionModel => "judge",
    }
}

fn start(folder: &Path) -> Watched {
    let machine = machine_path();
    let files = machine
        .clone()
        .and_then(|machine| ResolvedConfig::resolve(folder, &machine).map_err(|e| e.to_string()))
        .and_then(|resolved| settings(&resolved));
    let changed = folder.to_owned();
    let on_change = move |files| mods::request(Request::ConfigChanged { folder: changed.clone(), files });
    let subscription = machine
        .and_then(|machine| watch(folder, &machine, on_change))
        .inspect_err(|e| tracing::warn!("{}: {e}", folder.display()))
        .ok();
    Watched { files, _subscription: subscription }
}

fn machine_path() -> Result<PathBuf, String> {
    DaemonConfig::default_path().map_err(|e| e.to_string())
}

fn settings(resolved: &ResolvedConfig) -> Files {
    resolved.settings_files().map_err(|e| e.to_string())
}

fn to_json(files: &Files) -> Value {
    let files = match files {
        Ok(files) => files,
        Err(error) => return unavailable(error),
    };
    let of = |file: ConfigFile| {
        files.iter().find(|settings| settings.file == file).map(|settings| {
            let values: serde_json::Map<String, Value> =
                settings.fields.iter().map(|field| (field.setting.key.clone(), field.json())).collect();
            let sources: serde_json::Map<String, Value> = settings
                .fields
                .iter()
                .map(|field| (field.setting.key.clone(), json!(ValueSource::from(field.setting.source))))
                .collect();
            json!({ "path": settings.path, "settings": values, "sources": sources })
        })
    };
    json!({ "manifest": of(ConfigFile::Manifest), "machine": of(ConfigFile::Machine), "error": null })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Holds one place as if `configPlaces()` had read it, without a watch on its files.
    pub(crate) fn hold_a_place() {
        let current = Some(Ok(vec![Place::default()]));
        PLACES.with_borrow_mut(|places| *places = Some(WatchedPlaces { current, _subscription: None }));
    }

    pub(crate) fn holds_places() -> bool {
        PLACES.with_borrow(Option::is_some)
    }

    #[test]
    fn a_prompt_belongs_to_the_group_of_the_sessions_that_read_it() {
        // Setup
        let readers = [
            (Reader::Roles(&[Role::Aeon, Role::Spec, Role::Implementation]), "every"),
            (Reader::Roles(&[Role::Spec, Role::Aeon]), "every"),
            (Reader::Roles(&[Role::Aeon]), "aeon"),
            (Reader::Roles(&[Role::Spec, Role::Implementation, Role::Reviewer]), "issue"),
            (Reader::Roles(&[Role::Spec]), "spec"),
            (Reader::Roles(&[Role::Implementation]), "implementation"),
            (Reader::Roles(&[Role::Reviewer]), "reviewer"),
            (Reader::SessionsWithHook("stop"), "hook"),
            (Reader::DecisionModel, "judge"),
        ];

        for (read_by, group) in readers {
            // Execute
            let found = reader(read_by);

            // Assert
            assert_eq!(found, group, "{read_by:?}");
        }
    }

    #[test]
    fn each_skill_comes_with_its_own_text_and_the_roles_that_get_it() {
        // Execute
        let prompts = prompts();

        // Assert
        let skills: BTreeMap<&str, &Value> = prompts["prompts"]
            .as_array()
            .expect("prompts")
            .iter()
            .filter(|prompt| prompt["reader"] == "skill")
            .map(|skill| (skill["name"].as_str().expect("name"), skill))
            .collect();
        assert_eq!(skills.len(), SKILLS.len());
        for (name, skill) in &skills {
            assert!(skill["text"].as_str().expect("text").contains(&format!("name: {name}\n")), "{name}");
            assert_eq!(skill["source"], format!("skills/{name}/SKILL.md"));
        }
        let everyone: Vec<&str> = Role::ALL.iter().map(Role::as_str).chain(["archon"]).collect();
        assert_eq!(skills["mending"]["roles"], json!(everyone));
        assert_eq!(skills["implementation-flow"]["roles"], json!(["implementation"]));
    }

    #[test]
    fn places_that_are_not_read_yet_are_an_empty_list_without_an_error() {
        // Execute
        let places = no_places();

        // Assert
        assert_eq!(places, json!({ "places": [], "error": null }));
    }

    #[test]
    fn places_that_arrive_after_the_watch_stopped_are_dropped() {
        std::thread::spawn(|| {
            // Setup
            hold_a_place();
            let is_kept_while_watched = store_places(Ok(Vec::new()));

            // Execute
            stop_places();
            let is_kept_after = store_places(Ok(vec![Place::default()]));

            // Assert
            assert!(is_kept_while_watched);
            assert!(!is_kept_after && !holds_places());
        })
        .join()
        .unwrap();
    }
}
