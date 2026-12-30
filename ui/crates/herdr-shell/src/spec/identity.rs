//! What tells apart the elements that a script gave no name.
//!
//! GPUI keeps the press, the focus, and the scroll position of an element under its identity and the identities around
//! it. A click is a press and a release on one identity, so an element that gets a new one in between loses the click,
//! and so does every button inside it.
//!
//! An element without a name is therefore counted among the elements of its own kind in the nearest landmark, and not
//! by its place in the description. A banner or a row that appears elsewhere on the page then changes no other
//! identity, and neither does a handler that an element gets while the button is down. One more element of the same kind,
//! earlier in the same landmark, still does, and so does a call of a lasting method that comes or goes. Only a name rules
//! that out.

use std::collections::HashMap;

use gpui::ElementId;

use super::{Component, SpecArena, SpecId, SpecNode, SpecOp, hashed, mix};

/// The methods for which `flex_element` gives an element an identity, except `id` and `role`, and that a script calls on
/// every draw of the element or on none. They tell its kind.
const LASTING_METHODS: [&str; 8] = [
    "key_context",
    "overflow_scroll",
    "overflow_scrollbar",
    "overflow_x_scroll",
    "overflow_x_scrollbar",
    "overflow_y_scroll",
    "overflow_y_scrollbar",
    "track_focus",
];

/// The other methods for which `flex_element` gives an element an identity. They can come and go during a press.
const PASSING_METHODS: [&str; 6] =
    ["aria_active_descendant", "aria_selected", "drag_paths", "tab_index", "tab_stop", "tooltip"];

impl SpecArena {
    /// Identifies every element that `roots` reach. Call it once the description is complete, before it is drawn.
    pub(crate) fn identify(&mut self, roots: &[SpecId]) {
        let mut counts = HashMap::<(u64, u64), u64>::new();
        let mut pending: Vec<_> = roots.iter().rev().map(|root| (*root, 0)).collect();
        while let Some((id, landmark)) = pending.pop() {
            let Some(node) = usize::try_from(id).ok().and_then(|at| self.nodes.get_mut(at)) else { continue };
            let (kind, is_landmark) = node.kind();
            let count = counts.entry((landmark, kind)).or_default();
            let identity = mix(mix(landmark, kind), *count);
            *count += 1;
            node.identity = Some(identity);
            let around = if is_landmark { identity } else { landmark };
            pending.extend(node.children().iter().rev().chain(node.slots()).map(|inner| (*inner, around)));
        }
    }

    /// Returns the identity of the element `id`, or its place in a description that was not identified.
    pub(crate) fn identity(&self, id: SpecId) -> u64 {
        self.node(id).and_then(|node| node.identity).unwrap_or_else(|| u64::from(id))
    }
}

impl SpecNode {
    /// Returns what this element has in common with others of its kind, and whether it is a landmark: an element that GPUI
    /// identifies, or any component but a box. The name decides the kind, or else the role, or else the lasting methods.
    /// Whatever can change during a press only tells a landmark from a box that GPUI does not identify.
    fn kind(&self) -> (u64, bool) {
        if let Some(id) = self.component().and_then(Component::own_id) {
            return (hashed(&id), true);
        }
        if let Some(name) = self.text_of("id") {
            return (hashed(&name), true);
        }
        let component = self.component().map_or(0, Component::shape);
        if let Some(role) = self.text_of("role") {
            return (mix(component, hashed(&role)), true);
        }
        let is_box = matches!(self.component(), None | Some(Component::Div | Component::HFlex | Component::VFlex));
        let is_landmark = !is_box || self.ops.iter().any(SpecOp::needs_identity);
        let lasting = LASTING_METHODS.iter().filter(|method| self.calls(method));
        let kind = lasting.fold(component, |kind, method| mix(kind, hashed(method)));
        (mix(kind, u64::from(is_landmark)), is_landmark)
    }

    fn calls(&self, method: &str) -> bool {
        self.ops.iter().any(|op| matches!(op, SpecOp::Method(name, _) if *name == method))
    }

    /// Returns the text that the last call of `method` took.
    fn text_of(&self, method: &str) -> Option<&str> {
        self.ops.iter().rev().find_map(|op| match op {
            SpecOp::Method(name, args) if *name == method => args.first()?.as_str().ok(),
            _ => None,
        })
    }

    fn slots(&self) -> impl Iterator<Item = &SpecId> {
        self.ops.iter().filter_map(|op| match op {
            SpecOp::Slot(_, element) => Some(element),
            _ => None,
        })
    }
}

impl SpecOp {
    /// Returns whether GPUI identifies an element because of this call.
    fn needs_identity(&self) -> bool {
        match self {
            SpecOp::Callback(..) | SpecOp::ActionCallback(..) => true,
            SpecOp::StateStyle(state, _) => *state != "hover",
            SpecOp::Method(name, _) => LASTING_METHODS.contains(name) || PASSING_METHODS.contains(name),
            SpecOp::NullaryStyle(_) | SpecOp::ParamStyle(..) | SpecOp::RegisteredMethod(_) | SpecOp::Slot(..) => false,
        }
    }
}

impl Component {
    /// Returns the identity that a component has without `id(...)`: the one its constructor took, or its retained state.
    pub(crate) fn own_id(&self) -> Option<ElementId> {
        Some(match self {
            Component::Button(id)
            | Component::Link(id)
            | Component::Checkbox(id)
            | Component::Switch(id)
            | Component::Tabs(id)
            | Component::Tab(id)
            | Component::Progress(id)
            | Component::Radio(id)
            | Component::Toggle(id)
            | Component::RadioGroup(id)
            | Component::ToggleGroup(id)
            | Component::Popover(id)
            | Component::HoverCard(id)
            | Component::Popup(id)
            | Component::Select(id)
            | Component::Combobox(id)
            // An or-pattern has to agree on the bindings it makes, not on how many
            // fields each variant carries, so the picker's focus handle costs it
            // nothing to sit here.
            | Component::DatePicker(id, _)
            | Component::Table(id)
            | Component::TableHeader(id)
            | Component::TableBody(id)
            | Component::TableCaption(id)
            | Component::TableRow(id, _)
            | Component::TableHead(id, _)
            | Component::TableCell(id, _)
            | Component::Scrollbar(id)
            // The group's id is also where base files the panel sizes, so motion
            // has to key off the same name rather than a tree position.
            | Component::Resizable(id, _) => ElementId::Name(id.clone().into()),
            // The list's name is also the name a `Scrollbar` pairs with and the
            // key its scroll position is filed under, so motion has to follow the
            // same name rather than a tree position.
            Component::VirtualList(spec) => ElementId::Name(spec.id().to_owned().into()),
            Component::List(spec) => ElementId::Name(spec.id().to_owned().into()),
            // One state, four parts, so the handle alone would give all four the
            // same motion channel. `SliderThumb` is left out on purpose: a range
            // slider has two of them on one state, so the thumb has none here
            // and keeps the script's `id(...)`.
            Component::Slider(handle) => {
                ElementId::NamedInteger("gpui-shell-slider".into(), *handle)
            }
            Component::SliderTrack(handle) => {
                ElementId::NamedInteger("gpui-shell-slider-track".into(), *handle)
            }
            Component::SliderIndicator(handle) => {
                ElementId::NamedInteger("gpui-shell-slider-indicator".into(), *handle)
            }
            Component::Input(handle) => {
                ElementId::NamedInteger("gpui-shell-input".into(), *handle)
            }
            Component::Textarea(handle) => {
                ElementId::NamedInteger("gpui-shell-textarea".into(), *handle)
            }
            // HERDR: stable identity across script editor renders.
            Component::Editor(handle) => {
                ElementId::NamedInteger("gpui-shell-editor".into(), *handle)
            }
            Component::NumberInput(handle) => {
                ElementId::NamedInteger("gpui-shell-number-input".into(), *handle)
            }
            Component::OtpInput(handle) => {
                ElementId::NamedInteger("gpui-shell-otp-input".into(), *handle)
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;
    use crate::value::Bridged;

    #[derive(Clone, Copy, Debug)]
    enum Mark {
        Plain,
        Named(u8),
        Role(&'static str),
        ScrollArea,
        AccordionItem,
        Handler(&'static str),
    }

    /// What a page gains between two draws.
    #[derive(Clone, Copy, Debug)]
    enum Change {
        None,
        /// An element with a text, in front of the children of an element.
        Banner(usize, Mark),
        /// A call on an element.
        Call(usize, Call),
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Call {
        Handler,
        HoverStyle,
        Animation,
    }

    fn marks_without_handlers() -> impl Strategy<Value = Mark> {
        prop_oneof![
            Just(Mark::Plain),
            (0_u8..3).prop_map(Mark::Named),
            prop_oneof![Just("list"), Just("group")].prop_map(Mark::Role),
            Just(Mark::ScrollArea),
            Just(Mark::AccordionItem),
        ]
    }

    fn marks() -> impl Strategy<Value = Mark> {
        prop_oneof![
            4 => marks_without_handlers(),
            1 => prop_oneof![Just("on_click"), Just("on_hover")].prop_map(Mark::Handler),
        ]
    }

    /// Adds an element to `arena` and returns it.
    fn element(arena: &mut SpecArena, mark: Mark) -> SpecId {
        if matches!(mark, Mark::AccordionItem) {
            return arena.push(Component::AccordionItem);
        }
        let id = arena.push(Component::Div);
        let text = |text: String| [Bridged::Str(text)].into_iter().collect();
        let op = match mark {
            Mark::Plain | Mark::AccordionItem => return id,
            Mark::ScrollArea => SpecOp::Method("overflow_y_scroll", [].into_iter().collect()),
            Mark::Named(name) => SpecOp::Method("id", text(format!("name-{name}"))),
            Mark::Role(role) => SpecOp::Method("role", text(role.to_owned())),
            Mark::Handler(event) => SpecOp::Callback(event, 0),
        };
        arena.push_op(id, op).expect("a new element takes ops");
        id
    }

    fn call(arena: &mut SpecArena, id: SpecId, call: Call) {
        let op = match call {
            Call::Handler => SpecOp::Callback("on_mouse_move", 0),
            Call::HoverStyle => SpecOp::StateStyle("hover", arena.push(Component::Div)),
            Call::Animation => SpecOp::Method("loop", [Bridged::Str("opacity".to_owned())].into_iter().collect()),
        };
        arena.push_op(id, op).expect("an element without a parent takes ops");
    }

    /// Describes a tree whose element `n + 1` is inside one of the elements before it, after `change`, and returns the
    /// elements. The script makes a banner first.
    fn tree(elements: &[(Mark, Index)], change: Change) -> (SpecArena, Vec<SpecId>) {
        let mut arena = SpecArena::new();
        let banner = match change {
            Change::Banner(at, mark) => {
                Some((at, element(&mut arena, mark), arena.push(Component::Text("Saved".into()))))
            }
            Change::None | Change::Call(..) => None,
        };
        let root = element(&mut arena, Mark::Plain);
        let mut ids = vec![root];
        let mut inside = vec![Vec::new()];
        for (mark, parent) in elements {
            inside[parent.index(ids.len())].push(ids.len());
            ids.push(element(&mut arena, *mark));
            inside.push(Vec::new());
        }
        if let Change::Call(at, made) = change {
            call(&mut arena, ids[at], made);
        }
        // Attach from the last element to the first, because an element takes no children once it has a parent.
        for (at, children) in inside.iter().enumerate().rev() {
            if let Some((_, banner, text)) = banner.filter(|(inside, ..)| *inside == at) {
                arena.attach(banner, text).expect("a new element takes children");
                arena.attach(ids[at], banner).expect("an element without a parent takes children");
            }
            for child in children {
                arena.attach(ids[at], ids[*child]).expect("an element has one parent");
            }
        }
        arena.identify(&[root]);
        (arena, ids)
    }

    /// Returns the identity of each landmark of a tree, in the order of `elements`.
    fn landmarks(elements: &[(Mark, Index)], change: Change) -> Vec<u64> {
        let (arena, ids) = tree(elements, change);
        let marked = elements.iter().zip(&ids[1..]).filter(|((mark, _), _)| !matches!(mark, Mark::Plain));
        marked.map(|(_, id)| arena.identity(*id)).collect()
    }

    proptest! {
        #[test]
        fn no_two_elements_of_a_page_share_an_identity(
            elements in prop::collection::vec((marks(), any::<Index>()), 0..40),
        ) {
            // Setup
            let (arena, ids) = tree(&elements, Change::None);

            // Execute
            let distinct: HashSet<_> = ids.iter().map(|id| arena.identity(*id)).collect();

            // Assert
            prop_assert_eq!(distinct.len(), ids.len());
        }

        #[test]
        fn a_banner_anywhere_on_the_page_changes_the_identity_of_no_landmark(
            elements in prop::collection::vec((marks(), any::<Index>()), 1..40),
            at in any::<Index>(),
        ) {
            // Setup
            let banner = Change::Banner(at.index(elements.len() + 1), Mark::Plain);

            // Execute
            let (before, after) = (landmarks(&elements, Change::None), landmarks(&elements, banner));

            // Assert
            prop_assert_eq!(before, after);
        }

        #[test]
        fn a_banner_with_a_handler_changes_the_identity_of_no_landmark_without_one(
            elements in prop::collection::vec((marks_without_handlers(), any::<Index>()), 1..40),
            at in any::<Index>(),
        ) {
            // Setup
            let banner = Change::Banner(at.index(elements.len() + 1), Mark::Handler("on_click"));

            // Execute
            let (before, after) = (landmarks(&elements, Change::None), landmarks(&elements, banner));

            // Assert
            prop_assert_eq!(before, after);
        }

        #[test]
        fn a_call_that_comes_during_a_press_changes_the_identity_of_no_landmark(
            elements in prop::collection::vec((marks(), any::<Index>()), 1..40),
            at in any::<Index>(),
            made in prop_oneof![Just(Call::Handler), Just(Call::HoverStyle), Just(Call::Animation)],
        ) {
            // Setup
            let at = at.index(elements.len());
            // The first handler makes `flex_element` identify a plain element, which moves everything inside it.
            prop_assume!(made != Call::Handler || !matches!(elements[at].0, Mark::Plain));

            // Execute
            let before = landmarks(&elements, Change::None);
            let after = landmarks(&elements, Change::Call(at + 1, made));

            // Assert
            prop_assert_eq!(before, after);
        }
    }

    #[test]
    fn a_row_that_one_accordion_item_gains_changes_no_identity_in_the_item_after_it() {
        // Setup
        let row_of_the_second_item = |rows_of_the_first: usize| {
            let mut arena = SpecArena::new();
            let root = arena.push(Component::Div);
            let [first, second] = [(), ()].map(|()| arena.push(Component::AccordionItem));
            for _ in 0..rows_of_the_first {
                let row = element(&mut arena, Mark::Handler("on_click"));
                arena.attach(first, row).expect("a new element takes children");
            }
            let row = element(&mut arena, Mark::Handler("on_click"));
            arena.attach(second, row).expect("a new element takes children");
            for item in [first, second] {
                arena.attach(root, item).expect("a new element takes children");
            }
            arena.identify(&[root]);
            arena.identity(row)
        };

        // Execute
        let (before, after) = (row_of_the_second_item(1), row_of_the_second_item(2));

        // Assert
        assert_eq!(before, after);
    }
}
