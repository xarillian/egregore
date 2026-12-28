use super::{Adoption, adopt_layouts, dock};
use crate::layout::{Axis, ClonedFrom, Content, Node, Titlebar, property_tests::layout};
use crate::model::Model;
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::Value;
use std::collections::BTreeMap;

/// Terminals of two machines, labeled with the space and tab they belong to.
fn adoptions() -> impl Strategy<Value = Vec<Adoption>> {
    let terminal = (select(vec!["", "mac/"]), 0..12u8, 0..3u8, prop::option::of(0..2u8));
    prop::collection::vec(terminal, 0..12).prop_map(|terminals| {
        let adopted: BTreeMap<String, Adoption> = terminals
            .into_iter()
            .map(|(machine, terminal, space, tab)| {
                let address = format!("{machine}t{terminal}");
                let tab = tab.map(|tab| format!("{machine}s{space}-tab{tab}"));
                (address.clone(), (address, format!("{machine}s{space}"), tab))
            })
            .collect();
        adopted.into_values().collect()
    })
}

fn documents(model: &Model) -> [crate::mirror::Document; 2] {
    [None, Some("mac")].map(|machine| crate::mirror::Document::capture(model, machine))
}

proptest! {
    #[test]
    fn every_screen_adopts_the_same_terminals_into_the_same_document(
        (listed, shuffled) in adoptions().prop_flat_map(|listed| (Just(listed.clone()), Just(listed).prop_shuffle())),
    ) {
        // Setup
        let (mut here, mut there) = (Model::default(), Model::default());
        let folder = |address: &str| format!("/folder-of/{address}");
        let mut expected: Vec<_> = listed.iter().map(|(address, ..)| address.clone()).collect();
        expected.sort();

        // Execute
        adopt_layouts(&mut here, listed.clone(), folder);
        adopt_layouts(&mut there, shuffled, folder);
        adopt_layouts(&mut here, listed, folder);

        // Assert
        prop_assert_eq!(documents(&here), documents(&there));
        let mut adopted = here.all_addresses();
        adopted.sort();
        prop_assert_eq!(adopted, expected);
    }

    #[test]
    fn docking_a_mod_adds_it_on_its_side_and_keeps_everything_the_window_reads_from_the_root(
        mut layout in layout(),
        place in select(vec!["left", "right", "top", "bottom"]),
    ) {
        // Setup
        layout.titlebar = Some(Titlebar::Layout);
        layout.traffic_lights = Some([12.0, 9.0]);
        layout.window_blur = true;
        layout.preview = Some("layouts/mine.svg".into());
        layout.cloned_from = Some(ClonedFrom { name: "herdr".into(), version: "1.0.0".into() });
        let with_options = serde_json::json!({
            "type": "row",
            "children": [],
            "options": { "rail": { "kind": "switch", "label": "Rail", "default": false, "set": {} } },
        });
        layout.options = serde_json::from_value::<Node>(with_options).unwrap().options;
        layout.toast = Some("my-toast".into());
        layout.terminal_menu = Some("my-menu".into());
        layout.link_handlers = vec!["my-links".into()];
        let root_fields = |root: &Node| {
            let mut fields = serde_json::to_value(root).unwrap();
            let names = ["options", "titlebar", "traffic_lights", "window_blur", "preview", "cloned_from", "toast", "terminal_menu", "link_handlers"];
            names.map(|name| fields[name].take())
        };
        let shown = |root: &Node| root.visible_blocks().iter().map(|block| block.id.clone()).collect::<Vec<_>>();
        layout.hidden = false;
        let mut expected = shown(&layout);
        let mut docked = layout.clone();
        let block = Node::block("docked", Content::Mod { name: "new".into(), props: Value::Null });

        // Execute
        dock(&mut docked, block, place, "wrapper".into());

        // Assert
        expected.insert(if matches!(place, "left" | "top") { 0 } else { expected.len() }, "docked".into());
        prop_assert_eq!(shown(&docked), expected);
        prop_assert_eq!(docked.axis(), Some(if matches!(place, "left" | "right") { Axis::Row } else { Axis::Column }));
        prop_assert_eq!(root_fields(&docked), root_fields(&layout));
        prop_assert!(docked.id != "wrapper" || docked.divider.is_some(), "nothing to drag between the mod and the rest");
    }
}
