use super::*;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use serde_json::json;

fn axis() -> impl Strategy<Value = Axis> {
    select(vec![Axis::Row, Axis::Column])
}

fn terminal(id: &str) -> Node {
    Node::block(id, Content::Terminal { terminal: format!("terminal-of-{id}") })
}

/// A tab whose panes, `p0` onward, come from splitting one pane after another.
pub(crate) fn split_tab(splits: std::ops::Range<usize>) -> impl Strategy<Value = Node> {
    prop::collection::vec((any::<Index>(), axis()), splits).prop_map(|splits| {
        let mut root = Node::container("tab", Axis::Row, vec![terminal("p0")]);
        for (i, (target, axis)) in splits.into_iter().enumerate() {
            let target = target.get(&pane_ids(&root)).clone();
            root.split(&target, axis, terminal(&format!("p{}", i + 1)), format!("split{i}"));
        }
        root
    })
}

pub(crate) fn pane_ids(root: &Node) -> Vec<String> {
    root.panes().into_iter().map(|pane| pane.id.clone()).collect()
}

pub(crate) fn size() -> impl Strategy<Value = Size> {
    prop_oneof![
        (0.0f32..2000.0).prop_map(|px| Size::Px { px }),
        (0.01f32..20.0).prop_map(|weight| Size::Weight { weight }),
    ]
}

pub(crate) fn background() -> impl Strategy<Value = Background> {
    let color = "#[0-9a-f]{6}";
    prop_oneof![
        color.prop_map(Background::Color),
        ([color, color], 0.0f32..360.0).prop_map(|(gradient, angle)| Background::Gradient { gradient, angle }),
        ("[a-z]{1,8}[.]png", select(vec![Fit::Cover, Fit::Contain]))
            .prop_map(|(image, fit)| Background::Image { image, fit }),
    ]
}

pub(crate) fn line() -> impl Strategy<Value = Line> {
    (0.0f32..8.0, "[a-z]{3,8}").prop_map(|(width, color)| Line { width, color })
}

pub(crate) fn place() -> impl Strategy<Value = (Edge, Align)> {
    (
        select(vec![Edge::Top, Edge::Right, Edge::Bottom, Edge::Left]),
        select(vec![Align::Start, Align::Center, Align::End]),
    )
}

fn pane_frame() -> impl Strategy<Value = PaneFrame> {
    let header = prop::option::of(0.0f32..60.0).prop_map(|height| Header {
        content: HeaderContent::Mod { name: "title".into(), props: Value::Null },
        reveal: None,
        height,
        position: None,
        program_background: false,
    });
    (prop::option::of(header), prop::option::of(line()), prop::option::of(line()), prop::option::of(0.0f32..20.0))
        .prop_map(|(header, border, focus, gap)| PaneFrame { header, border, focus, gap, ..Default::default() })
}

fn content() -> impl Strategy<Value = Content> {
    prop_oneof![
        "t[0-9]{1,3}".prop_map(|terminal| Content::Terminal { terminal }),
        ("[a-z]{1,8}", select(vec![Value::Null, json!({ "count": 3, "nested": { "on": true } })]))
            .prop_map(|(name, props)| Content::Mod { name, props }),
        prop::option::of(pane_frame()).prop_map(|pane| Content::Context { tab: "active".into(), pane }),
        Just(Content::Agent { agent: "focused".into() }),
    ]
}

/// Puts the fields that a node of any kind can have on `node`.
fn dressed(node: impl Strategy<Value = Node>) -> impl Strategy<Value = Node> {
    let frame = select(vec![Frame::Drawn, Frame::Omitted]);
    let float = ("[a-z]{1,8}", place(), frame, any::<bool>()).prop_map(|(name, (edge, align), frame, hidden)| Float {
        id: String::new(),
        content: Content::Mod { name, props: Value::Null },
        edge,
        align,
        peek: None,
        frame,
        hidden,
    });
    (
        node,
        prop::option::of(size()),
        any::<bool>(),
        prop::option::of(background()),
        prop::option::of(6.0f32..72.0),
        prop::collection::vec(float, 0..3),
    )
        .prop_map(|(mut node, size, hidden, background, font_size, floating)| {
            (node.size, node.hidden, node.background, node.floating) = (size, hidden, background, floating);
            node.look.font_size = font_size;
            node
        })
}

/// Any tree of blocks, rows, columns and stacks, as a layout file can hold it. Every node and float
/// has an id of its own.
pub(crate) fn layout() -> impl Strategy<Value = Node> {
    let block = dressed(content().prop_map(|content| Node::block("", content)));
    let tree = block.prop_recursive(3, 20, 4, |child| {
        let kind = (prop::collection::vec(child, 0..4), 0..3, any::<Option<Index>>());
        dressed(kind.prop_map(|(children, kind, active)| {
            Node::new(
                "",
                match kind {
                    0 => Kind::Row { children },
                    1 => Kind::Column { children },
                    _ => {
                        let active = active
                            .filter(|_| !children.is_empty())
                            .map(|i| format!("child-{}", i.index(children.len())));
                        Kind::Stack { children, active, header: None }
                    }
                },
            )
        }))
    });
    tree.prop_map(|mut root| {
        name_nodes(&mut root, &mut 0);
        root
    })
}

/// Gives `node` and everything in it ids, and points each stack's `child-<index>` at that child.
fn name_nodes(node: &mut Node, next: &mut usize) {
    let mut fresh = |prefix: &str| {
        *next += 1;
        format!("{prefix}{next}")
    };
    node.id = fresh("n");
    for float in &mut node.floating {
        float.id = fresh("float");
    }
    for child in node.children_mut().into_iter().flatten() {
        name_nodes(child, next);
    }
    if let Kind::Stack { children, active: Some(active), .. } = &mut node.kind {
        let index: usize = active["child-".len()..].parse().unwrap();
        *active = children[index].id.clone();
    }
}

fn weight(node: &Node) -> f32 {
    match node.size {
        Some(Size::Weight { weight }) => weight,
        Some(Size::Px { .. }) => 0.0,
        None => 1.0,
    }
}

/// Writes out the weight a node without a size has.
fn with_weights(mut node: Node) -> Node {
    node.size.get_or_insert(Size::Weight { weight: 1.0 });
    if let Some(children) = node.children_mut() {
        *children = std::mem::take(children).into_iter().map(with_weights).collect();
    }
    node
}

fn is_split(node: &Node) -> bool {
    node.axis().is_some()
}

proptest! {
    #[test]
    fn a_pane_without_a_matching_label_keeps_its_ordinary_header(
        mut frame in pane_frame(),
        labelled in prop::option::of(0.0f32..4000.0),
        value in "[a-z]{0,6}",
        width in 0.0f32..4000.0,
    ) {
        let label = TerminalLabel::try_from("egregore.role=aeon".to_owned()).map_err(TestCaseError::fail)?;
        let header = Header {
            content: HeaderContent::Mod { name: "banner".into(), props: Value::Null },
            reveal: None,
            height: Some(118.0),
            position: None,
            program_background: false,
        };
        frame.labelled_headers = vec![LabelledHeader { label, wider_than: labelled, header }];
        prop_assume!(value != "aeon");
        for labels in [Value::Null, json!({}), json!({ "egregore.role": value }), json!({ "other": "aeon" })] {
            prop_assert_eq!(frame.header_for(&labels, width), frame.header.as_ref());
        }
    }
}

proptest! {
    #[test]
    fn a_split_puts_the_new_pane_right_after_its_target(tab in split_tab(0..8), target in any::<Index>(), axis in axis()) {
        // Setup
        let mut expected = pane_ids(&tab);
        let at = target.index(expected.len());
        let target = expected[at].clone();
        expected.insert(at + 1, "new".into());
        let mut split = tab;

        // Execute
        let done = split.split(&target, axis, terminal("new"), "wrapper".into());

        // Assert
        prop_assert!(done);
        prop_assert_eq!(pane_ids(&split), expected);
        prop_assert_eq!(split.parent_of("new").and_then(Node::axis), Some(axis));
    }

    #[test]
    fn closing_a_pane_that_was_just_split_off_restores_the_tab(tab in split_tab(0..8), target in any::<Index>(), axis in axis()) {
        // Setup
        let mut closed = tab.clone();
        closed.split(target.get(&pane_ids(&tab)), axis, terminal("new"), "wrapper".into());

        // Execute
        closed.remove("new");

        // Assert
        prop_assert_eq!(with_weights(closed), with_weights(tab));
    }

    #[test]
    fn closing_a_pane_keeps_the_others_in_order_and_gives_its_share_to_its_siblings(
        tab in split_tab(1..10),
        pane in any::<Index>(),
    ) {
        // Setup
        let mut rest = pane_ids(&tab);
        let closed = rest.remove(pane.index(rest.len()));
        let siblings = tab.parent_of(&closed).unwrap().clone();
        let mut after = tab;

        // Execute
        let removed = after.remove(&closed);

        // Assert
        prop_assert_eq!(removed.map(|node| node.id), Some(closed));
        prop_assert_eq!(pane_ids(&after), rest);
        let lone = after.walk().into_iter().skip(1).find(|node| is_split(node) && node.children().len() < 2);
        prop_assert!(lone.is_none(), "{lone:?}");
        if siblings.children().len() > 2 {
            let share = |parent: &Node| parent.children().iter().map(weight).sum::<f32>();
            let (before, now) = (share(&siblings), share(after.find(&siblings.id).unwrap()));
            prop_assert!((before - now).abs() < 0.001, "{before} became {now}");
        }
    }

    #[test]
    fn swapping_two_panes_changes_only_their_places_and_swapping_again_restores_the_tab(
        tab in split_tab(1..10),
        (a, b) in any::<(Index, Index)>(),
    ) {
        // Setup
        let mut expected = pane_ids(&tab);
        let i = a.index(expected.len());
        let j = (i + 1 + b.index(expected.len() - 1)) % expected.len();
        let (a, b) = (expected[i].clone(), expected[j].clone());
        expected.swap(i, j);
        let sizes = |root: &Node| root.walk().iter().map(|node| node.size).collect::<Vec<_>>();
        let mut swapped = tab.clone();

        // Execute
        let done = swapped.swap(&a, &b);
        let once = swapped.clone();
        swapped.swap(&a, &b);

        // Assert
        prop_assert!(done);
        prop_assert_eq!(pane_ids(&once), expected);
        prop_assert_eq!(sizes(&once), sizes(&tab));
        prop_assert_eq!(swapped, tab);
    }

    #[test]
    fn a_node_never_swaps_with_one_inside_it(layout in layout(), node in any::<Index>()) {
        // Setup
        let inner = node.get(&layout.walk()).id.clone();
        let mut after = layout.clone();

        for outer in layout.path_to(&inner).unwrap() {
            // Execute
            let done = after.swap(&outer, &inner);

            // Assert
            prop_assert!(!done, "{outer} swapped with {inner}");
        }
        prop_assert_eq!(after, layout);
    }

    #[test]
    fn a_layout_reads_back_from_its_json_unchanged(layout in layout()) {
        // Execute
        let read: Node = serde_json::from_str(&serde_json::to_string(&layout).unwrap()).unwrap();

        // Assert
        prop_assert_eq!(read, layout);
    }

    #[test]
    fn a_float_dropped_where_it_sits_stays_there((edge, align) in place(), width in 10.0f32..4000.0, height in 10.0f32..4000.0) {
        // Setup
        let along = match align {
            Align::Start => 1.0 / 6.0,
            Align::Center => 0.5,
            Align::End => 5.0 / 6.0,
        };
        let (x, y) = match edge {
            Edge::Left => (0.0, along * height),
            Edge::Right => (width, along * height),
            Edge::Top => (along * width, 0.0),
            Edge::Bottom => (along * width, height),
        };

        // Execute
        let settled = snap(x, y, width, height);

        // Assert
        prop_assert_eq!(settled, (edge, align));
    }
}

fn saved_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        "[a-d]".prop_map(Value::from),
        Just(json!(["a"])),
    ]
}

proptest! {
    #[test]
    fn a_saved_choice_that_a_layout_does_not_offer_falls_back_to_one_it_does(switch in saved_value(), choice in saved_value()) {
        // Setup
        let layout: Node = serde_json::from_value(json!({
            "id": "root", "type": "row", "children": [],
            "options": {
                "wide": { "kind": "switch", "label": "Wide", "default": true },
                "tone": { "kind": "choice", "label": "Tone", "default": "b", "choices": [
                    { "value": "a", "label": "A" }, { "value": "b", "label": "B" }
                ] },
            },
        }))
        .unwrap();

        // Execute
        let resolved = layout.resolve_options(&json!({ "wide": switch, "tone": choice }));

        // Assert
        prop_assert_eq!(&resolved["wide"], &if switch.is_boolean() { switch } else { json!(true) });
        prop_assert_eq!(&resolved["tone"], &if choice == "a" { choice } else { json!("b") });
    }

    #[test]
    fn an_option_shows_what_it_says_and_never_a_block_whose_mod_is_missing(
        layout in layout(),
        patches in prop::collection::vec((any::<bool>(), any::<Index>(), any::<bool>()), 1..8),
        on in any::<bool>(),
        installed in prop::collection::hash_set(0usize..40, 0..40),
    ) {
        // Setup
        let mut set = json!({ "on": {}, "off": {} });
        for (value, node, hidden) in patches {
            let id = &node.get(&layout.walk()).id;
            set[if value { "on" } else { "off" }][id] = json!({ "hidden": hidden });
        }
        let mut file = serde_json::to_value(name_mods_after_nodes(layout)).unwrap();
        file["options"] = json!({ "rail": { "kind": "switch", "label": "Rail", "default": false, "set": set } });
        let layout: Node = serde_json::from_value(file).unwrap();
        let installed = |name: &str| name["mod-n".len()..].parse().is_ok_and(|id| installed.contains(&id));
        let required: BTreeSet<_> = layout.required_option_mods().map(str::to_owned).collect();

        // Execute
        let shown = layout.project_options(&layout, &json!({ "rail": on }), installed).unwrap();

        // Assert
        for block in shown.tree.visible_blocks() {
            if let Some(Content::Mod { name, .. }) = block.content() {
                prop_assert!(installed(name) || required.contains(name), "{name} is missing and shown");
            }
        }
        if shown.unavailable["rail"].is_null() {
            for (id, fields) in set[if on { "on" } else { "off" }].as_object().unwrap() {
                let missing = shown.missing_mod(id).is_some();
                prop_assert!(missing || shown.tree.find(id).unwrap().hidden == fields["hidden"], "{id}");
            }
        }
    }
}

/// Gives every block and float a mod of its own, so that a missing mod names one block.
fn name_mods_after_nodes(mut node: Node) -> Node {
    if let Kind::Block { content } = &mut node.kind {
        *content = Content::Mod { name: format!("mod-{}", node.id), props: Value::Null };
    }
    node.floating.clear();
    if let Some(children) = node.children_mut() {
        *children = std::mem::take(children).into_iter().map(name_mods_after_nodes).collect();
    }
    node
}
