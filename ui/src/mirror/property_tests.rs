use super::*;
use crate::model::property_tests::{Session, Step, steps};
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::{Value, json};

fn machine() -> impl Strategy<Value = Option<&'static str>> {
    select(vec![None, Some("mac")])
}

/// Another machine than `machine`, whose spaces the same window shows.
const OTHER: Option<&str> = Some("pi");

/// The spaces of `machine` after `here`, beside the ones of another machine after `there`.
fn screen(here: Vec<Step>, there: Vec<Step>, machine: Option<&str>) -> Model {
    let mut model = Model::default();
    for (steps, machine) in [(here, machine), (there, OTHER)] {
        Document::capture(&Session::after(steps).model, None).replace(&mut model, machine);
    }
    model
}

fn view(model: &Model) -> Value {
    serde_json::to_value(View::capture(model)).unwrap()
}

proptest! {
    #[test]
    fn a_machines_document_comes_back_as_it_was_and_leaves_the_other_machines_alone(
        here in steps(),
        there in steps(),
        newer in steps(),
        machine in machine(),
    ) {
        // Setup
        let mut model = screen(here, there, machine);
        let others = Document::capture(&model, OTHER);
        let document = Document::capture(&Session::after(newer).model, None);
        let sent = serde_json::to_string(&document).unwrap();

        // Execute
        serde_json::from_str::<Document>(&sent).unwrap().replace(&mut model, machine);

        // Assert
        prop_assert_eq!(Document::capture(&model, machine), document);
        prop_assert_eq!(Document::capture(&model, OTHER), others);
    }

    #[test]
    fn a_document_that_changes_nothing_leaves_what_this_screen_shows(steps in steps(), there in steps(), machine in machine()) {
        // Setup
        let mut model = Session::after(steps).model;
        Document::capture(&Session::after(there).model, None).replace(&mut model, OTHER);
        let before = view(&model);

        // Execute
        Document::capture(&model, None).replace(&mut model, None);
        Document::capture(&model, OTHER).replace(&mut model, OTHER);
        Document::capture(&model, machine).replace(&mut model, machine);

        // Assert
        prop_assert_eq!(view(&model), before);
    }

    #[test]
    fn a_saved_view_comes_back_after_a_restart(steps in steps()) {
        // Setup
        let model = Session::after(steps).model;
        let document = Document::capture(&model, None);
        let saved = serde_json::to_string(&View::capture(&model)).unwrap();

        // Execute
        let mut started = Model::default();
        document.replace(&mut started, None);
        serde_json::from_str::<View>(&saved).unwrap().apply_machine(&mut started, None);

        // Assert
        prop_assert_eq!(view(&started), view(&model));
    }

    #[test]
    fn fields_of_a_newer_build_survive_this_builds_changes(
        steps in steps(),
        machine in machine(),
        name in "future_[a-z]{1,8}",
        value in select(vec![json!(null), json!(3), json!("text"), json!({ "nested": [1, 2] })]),
    ) {
        // Setup
        let mut document = serde_json::to_value(Document::capture(&Session::after(steps).model, None)).unwrap();
        for space in document["spaces"].as_array_mut().unwrap() {
            space[&name] = value.clone();
            for tab in space["tabs"].as_array_mut().unwrap() {
                tab[&name] = value.clone();
            }
        }
        let mut model = Model::default();

        // Execute
        serde_json::from_value::<Document>(document.clone()).unwrap().replace(&mut model, machine);
        for space in &mut model.spaces {
            space.name = "renamed".into();
        }

        // Assert
        let mut expected = document;
        for space in expected["spaces"].as_array_mut().unwrap() {
            space["name"] = json!("renamed");
        }
        prop_assert_eq!(serde_json::to_value(Document::capture(&model, machine)).unwrap(), expected);
    }
}
