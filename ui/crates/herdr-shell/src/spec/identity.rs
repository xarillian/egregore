//! What tells apart the elements that a script gave no name.
//!
//! GPUI keeps the press, the focus, and the scroll position of an element under its identity and the identities around
//! it. A click is a press and a release on one identity, so an element that gets a new one in between loses the click,
//! and so does every button inside it.
//!
//! An element without a name is therefore counted among the elements of its own kind in the nearest landmark, and not
//! by its place in the description. A banner or a row that appears elsewhere on the page then changes no other
//! identity. One more element of the same kind, earlier in the same landmark, still does. Only a name rules that out.

use std::collections::HashMap;

use gpui::ElementId;

use super::{Component, SpecArena, SpecId, SpecNode, SpecOp, hashed, mix, static_name};

impl SpecArena {
    /// Identifies every element that `roots` reach. Call it once the description is complete, before it is drawn.
    pub(crate) fn identify(&mut self, roots: &[SpecId]) {
        let mut identities: Vec<u64> = (0..).take(self.nodes.len()).collect();
        let mut counts = HashMap::<(u64, u64), u64>::new();
        let mut pending: Vec<_> = roots.iter().rev().map(|root| (*root, 0)).collect();
        while let Some((id, landmark)) = pending.pop() {
            let Some(node) = self.node(id) else { continue };
            let (kind, is_landmark) = node.kind();
            let count = counts.entry((landmark, kind)).or_default();
            let identity = mix(mix(landmark, kind), *count);
            *count += 1;
            if let Some(of_node) = usize::try_from(id).ok().and_then(|at| identities.get_mut(at)) {
                *of_node = identity;
            }
            let around = if is_landmark { identity } else { landmark };
            pending.extend(node.children().iter().rev().chain(node.slots()).map(|inner| (*inner, around)));
        }
        self.identities = identities;
    }

    /// Returns the identity of the element `id`, or its place in a description that was not identified.
    pub(crate) fn identity(&self, id: SpecId) -> u64 {
        usize::try_from(id).ok().and_then(|at| self.identities.get(at).copied()).unwrap_or_else(|| u64::from(id))
    }
}

impl SpecNode {
    /// Returns what this element has in common with others of its kind, and whether it is a landmark: an element with a
    /// name, a role, a handler, or any other behavior. GPUI needs the identity of those. Styles and texts are left out,
    /// because they change while the element stays the same.
    fn kind(&self) -> (u64, bool) {
        let name = self.ops.iter().rev().find_map(|op| match op {
            SpecOp::Method("id", args) => {
                args.first()?.as_str().ok().map(|name| ElementId::Name(name.to_owned().into()))
            }
            _ => None,
        });
        if let Some(name) = self.component().and_then(Component::own_id).or(name) {
            return (hashed(&name), true);
        }
        let marks = self.ops.iter().filter_map(|op| match op {
            SpecOp::Method("role", args) => args.first()?.as_str().ok().map(|role| hashed(&role)),
            SpecOp::Method(name, _) | SpecOp::Callback(name, _) | SpecOp::StateStyle(name, _) => {
                Some(static_name(name))
            }
            SpecOp::RegisteredMethod(method) => Some(static_name(method.name())),
            SpecOp::ActionCallback(name, _) => Some(hashed(name)),
            SpecOp::NullaryStyle(_) | SpecOp::ParamStyle(..) | SpecOp::Slot(..) => None,
        });
        let component = self.component().map_or(0, Component::shape);
        marks.fold((component, false), |(kind, _), mark| (mix(kind, mark), true))
    }

    fn slots(&self) -> impl Iterator<Item = &SpecId> {
        self.ops.iter().filter_map(|op| match op {
            SpecOp::Slot(_, element) => Some(element),
            _ => None,
        })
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
            | Component::DatePicker(id, _) => ElementId::Name(id.clone().into()),
            // One arm for all seven: an or-pattern only has to agree on the
            // bindings it makes, not on how many fields each variant carries, so
            // the indexed three sit here beside the rest.
            Component::Table(id)
            | Component::TableHeader(id)
            | Component::TableBody(id)
            | Component::TableCaption(id)
            | Component::TableRow(id, _)
            | Component::TableHead(id, _)
            | Component::TableCell(id, _) => ElementId::Name(id.clone().into()),
            Component::Scrollbar(id) => ElementId::Name(id.clone().into()),
            // The list's name is also the name a `Scrollbar` pairs with and the
            // key its scroll position is filed under, so motion has to follow the
            // same name rather than a tree position.
            Component::VirtualList(spec) => ElementId::Name(spec.id().to_owned().into()),
            Component::List(spec) => ElementId::Name(spec.id().to_owned().into()),
            // The group's id is also where base files the panel sizes, so motion
            // has to key off the same name rather than a tree position.
            Component::Resizable(id, _) => ElementId::Name(id.clone().into()),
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

    #[derive(Clone, Debug)]
    enum Mark {
        Plain,
        Named(u8),
        Role(&'static str),
        Handler(&'static str),
    }

    fn marks() -> impl Strategy<Value = Mark> {
        prop_oneof![
            Just(Mark::Plain),
            (0_u8..3).prop_map(Mark::Named),
            prop_oneof![Just("list"), Just("group")].prop_map(Mark::Role),
            prop_oneof![Just("on_click"), Just("on_hover")].prop_map(Mark::Handler),
        ]
    }

    /// Adds an element to `arena` and returns it.
    fn element(arena: &mut SpecArena, mark: &Mark) -> SpecId {
        let id = arena.push(Component::Div);
        let text = |text: String| [Bridged::Str(text)].into_iter().collect();
        let op = match mark {
            Mark::Plain => return id,
            Mark::Named(name) => SpecOp::Method("id", text(format!("name-{name}"))),
            Mark::Role(role) => SpecOp::Method("role", text((*role).to_owned())),
            Mark::Handler(event) => SpecOp::Callback(event, 0),
        };
        arena.push_op(id, op).expect("a new element takes ops");
        id
    }

    /// Describes a tree whose element `n + 1` is inside one of the elements before it, and returns the elements. The
    /// one at `banner` gets a plain element with a text in front of its children, which the script made first.
    fn tree(elements: &[(Mark, Index)], banner: Option<usize>) -> (SpecArena, Vec<SpecId>) {
        let mut arena = SpecArena::new();
        let banner = banner.map(|at| (at, arena.push(Component::Div), arena.push(Component::Text("Saved".into()))));
        let root = element(&mut arena, &Mark::Plain);
        let mut ids = vec![root];
        let mut inside = vec![Vec::new()];
        for (mark, parent) in elements {
            inside[parent.index(ids.len())].push(ids.len());
            ids.push(element(&mut arena, mark));
            inside.push(Vec::new());
        }
        // Attach from the last element to the first, because an element takes no children once it has a parent.
        for (at, children) in inside.iter().enumerate().rev() {
            if let Some((_, plain, text)) = banner.filter(|(inside, ..)| *inside == at) {
                arena.attach(plain, text).expect("a new element takes children");
                arena.attach(ids[at], plain).expect("an element without a parent takes children");
            }
            for child in children {
                arena.attach(ids[at], ids[*child]).expect("an element has one parent");
            }
        }
        arena.identify(&[root]);
        (arena, ids)
    }

    proptest! {
        #[test]
        fn no_two_elements_of_a_page_share_an_identity(
            elements in prop::collection::vec((marks(), any::<Index>()), 0..40),
        ) {
            // Setup
            let (arena, ids) = tree(&elements, None);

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
            let banner = at.index(elements.len() + 1);

            // Execute
            let (before, ids) = tree(&elements, None);
            let (after, ids_after) = tree(&elements, Some(banner));

            // Assert
            for (at, (mark, _)) in elements.iter().enumerate().filter(|(_, (mark, _))| !matches!(mark, Mark::Plain)) {
                let (old, new) = (before.identity(ids[at + 1]), after.identity(ids_after[at + 1]));
                prop_assert_eq!(old, new, "{:?} at {}", mark, at);
            }
        }
    }
}
