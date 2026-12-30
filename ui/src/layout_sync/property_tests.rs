use super::*;
use crate::layout::property_tests::{background, layout, line, place, size};
use proptest::prelude::*;
use proptest::sample::Index;

/// Something the person clicks or drags in a layout, on a node picked by index.
#[derive(Clone, Debug)]
enum Click {
    Resize(Size),
    ShowOrHide,
    Select(Index),
    Background(Background),
    FontSize(f32),
    PaneBorder(Line),
    MoveFloat(Index, (Edge, Align)),
    ShowOrHideFloat(Index),
    Theme(String),
}

fn click() -> impl Strategy<Value = Click> {
    prop_oneof![
        size().prop_map(Click::Resize),
        Just(Click::ShowOrHide),
        any::<Index>().prop_map(Click::Select),
        background().prop_map(Click::Background),
        (6.0f32..72.0).prop_map(Click::FontSize),
        line().prop_map(Click::PaneBorder),
        (any::<Index>(), place()).prop_map(|(float, place)| Click::MoveFloat(float, place)),
        any::<Index>().prop_map(Click::ShowOrHideFloat),
        "[a-z]{3,8}".prop_map(Click::Theme),
    ]
}

fn clicks() -> impl Strategy<Value = Vec<(Index, Click)>> {
    prop::collection::vec((any::<Index>(), click()), 0..8)
}

fn after_clicks(file: &Node, clicks: &[(Index, Click)]) -> Node {
    let mut layout = file.clone();
    for (node, click) in clicks {
        let id = node.get(&layout.walk()).id.clone();
        if let Click::Theme(name) = click {
            layout.look.theme = Some(ThemeChoice::One(name.clone()));
        }
        let node = layout.find_mut(&id).unwrap();
        match click {
            Click::Resize(size) => node.size = Some(*size),
            Click::ShowOrHide => node.hidden = !node.hidden,
            Click::Select(child) if !node.children().is_empty() => {
                let child = child.get(node.children()).id.clone();
                node.select(&id, &child);
            }
            Click::Background(background) => node.background = Some(background.clone()),
            Click::FontSize(size) => node.look.font_size = Some(*size),
            Click::PaneBorder(line) => {
                if let Some(pane) = pane_mut(node) {
                    pane.border = Some(line.clone());
                }
            }
            Click::MoveFloat(float, (edge, align)) if !node.floating.is_empty() => {
                let at = float.index(node.floating.len());
                (node.floating[at].edge, node.floating[at].align) = (*edge, *align);
            }
            Click::ShowOrHideFloat(float) if !node.floating.is_empty() => {
                let at = float.index(node.floating.len());
                node.floating[at].hidden = !node.floating[at].hidden;
            }
            Click::Select(_) | Click::MoveFloat(..) | Click::ShowOrHideFloat(_) | Click::Theme(_) => {}
        }
    }
    layout
}

fn number() -> impl Strategy<Value = Value> {
    prop_oneof![
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        any::<i32>().prop_map(|n| Value::from(f64::from(n))),
    ]
}

/// Any JSON, with the numbers that `number` makes.
pub(crate) fn json_with(number: impl Strategy<Value = Value> + 'static) -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        1 => Just(Value::Null),
        1 => any::<bool>().prop_map(Value::from),
        4 => number,
        1 => any::<String>().prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 16, 4, |value| {
        prop_oneof![
            prop::collection::vec(value.clone(), 0..4).prop_map(Value::from),
            prop::collection::btree_map(any::<String>(), value, 0..4).prop_map(|map| map.into_iter().collect()),
        ]
    })
}

proptest! {
    #[test]
    fn saved_clicks_bring_back_the_layout_the_person_left(file in layout(), clicks in clicks()) {
        // Setup
        let left = after_clicks(&file, &clicks);
        let saved = serde_json::to_string(&State::between(&file, &left)).unwrap();

        // Execute
        let mut state: State = serde_json::from_str(&saved).unwrap();
        state.forget_since_saved(&file);
        let mut opened = file;
        state.apply(&mut opened);

        // Assert
        prop_assert_eq!(opened, left);
    }

    #[test]
    fn clicks_alone_never_change_the_layout_file(file in layout(), clicks in clicks()) {
        // Setup
        let now = after_clicks(&file, &clicks);

        // Execute
        let to_save = without_clicks(&file, &now);

        // Assert
        prop_assert_eq!(to_save, file);
    }

    #[test]
    fn an_edit_to_the_file_wins_over_a_click_on_the_same_field_and_no_other(
        file in layout(),
        clicks in clicks(),
        edits in clicks(),
    ) {
        // Setup
        let left = after_clicks(&file, &clicks);
        let edited = after_clicks(&file, &edits);
        let mut state = State::between(&file, &left);
        state.file = serde_json::to_value(&file).ok();

        // Execute
        state.forget_since_saved(&edited);
        let mut opened = edited.clone();
        state.apply(&mut opened);

        // Assert
        for node in opened.walk() {
            let [was, clicked, set] = [&file, &left, &edited].map(|root| root.find(&node.id).unwrap());
            prop_assert_eq!(node.size, if set.size == was.size { clicked.size } else { set.size });
            prop_assert_eq!(node.hidden, if set.hidden == was.hidden { clicked.hidden } else { set.hidden });
            prop_assert_eq!(active(node), if active(set) == active(was) { active(clicked) } else { active(set) });
            let background = if set.background == was.background { clicked } else { set };
            prop_assert_eq!(&node.background, &background.background);
        }
        // A file that stops naming a theme leaves the person's pick in place.
        let names_another = edited.look.theme.is_some() && edited.look.theme != file.look.theme;
        let theme = if names_another || left.look.theme == file.look.theme { &edited } else { &left };
        prop_assert_eq!(&opened.look.theme, &theme.look.theme);
    }

    #[test]
    fn a_layout_reads_back_from_its_file_unchanged(layout in layout()) {
        // Execute
        let read: Node = serde_json::from_str(&text_of(&layout)).unwrap();

        // Assert
        prop_assert_eq!(read, layout);
    }

    #[test]
    fn normalizing_changes_how_a_number_is_written_and_never_its_value(value in json_with(number())) {
        // Setup
        fn same(a: &Value, b: &Value) -> bool {
            match (a, b) {
                (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
                (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
                (Value::Object(a), Value::Object(b)) => {
                    a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
                }
                _ => a == b,
            }
        }
        let mut once = value.clone();

        // Execute
        normalize(&mut once);
        let mut twice = once.clone();
        normalize(&mut twice);

        // Assert
        prop_assert!(same(&value, &once), "{value} became {once}");
        prop_assert_eq!(twice, once);
    }
}
