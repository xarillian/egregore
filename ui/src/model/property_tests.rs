use super::*;
use crate::layout::Edge;
use crate::layout::property_tests::split_tab;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use std::collections::BTreeSet;

/// One thing a person does with spaces, tabs and panes. An index picks what it is done to.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    AddSpace,
    AddSpaceUnshown,
    AddTab(Index),
    AddTabUnselected(Index),
    Split(Index, Axis),
    MovePane(Index, Index, Option<Edge>),
    SwapPanes(Index, Index),
    RemovePane(Index),
    RemoveTab(Index),
    RemoveSpace(Index),
    ToggleZoom(Index),
    FocusPane(Index),
    SelectTab(Index),
    Settle(Index),
    Unsettle(Index),
    MoveTab(Index, usize),
    ShiftTab(Index, i64),
    MoveSpace(Index, usize),
}

pub(crate) fn steps() -> impl Strategy<Value = Vec<Step>> {
    let index = any::<Index>;
    let edge = prop::option::of(select(vec![Edge::Top, Edge::Right, Edge::Bottom, Edge::Left]));
    let step = prop_oneof![
        2 => Just(Step::AddSpace),
        1 => Just(Step::AddSpaceUnshown),
        2 => index().prop_map(Step::AddTab),
        1 => index().prop_map(Step::AddTabUnselected),
        6 => (index(), select(vec![Axis::Row, Axis::Column])).prop_map(|(pane, axis)| Step::Split(pane, axis)),
        3 => (index(), index(), edge).prop_map(|(pane, target, edge)| Step::MovePane(pane, target, edge)),
        1 => (index(), index()).prop_map(|(pane, target)| Step::SwapPanes(pane, target)),
        2 => index().prop_map(Step::RemovePane),
        1 => index().prop_map(Step::RemoveTab),
        1 => index().prop_map(Step::RemoveSpace),
        2 => index().prop_map(Step::ToggleZoom),
        2 => index().prop_map(Step::FocusPane),
        1 => index().prop_map(Step::SelectTab),
        1 => index().prop_map(Step::Settle),
        1 => index().prop_map(Step::Unsettle),
        1 => (index(), 0usize..6).prop_map(|(tab, to)| Step::MoveTab(tab, to)),
        1 => (index(), -5i64..6).prop_map(|(tab, by)| Step::ShiftTab(tab, by)),
        1 => (index(), 0usize..6).prop_map(|(space, to)| Step::MoveSpace(space, to)),
    ];
    prop::collection::vec(step, 0..40)
}

fn pane_ids(model: &Model) -> Vec<String> {
    model.tabs().flat_map(|tab| tab.root.panes()).map(|pane| pane.id.clone()).collect()
}

/// A model, and the terminals that should be in it after the steps so far.
#[derive(Default)]
pub(crate) struct Session {
    pub(crate) model: Model,
    terminals: BTreeSet<String>,
    made: usize,
}

impl Session {
    pub(crate) fn after(steps: Vec<Step>) -> Session {
        let mut session = Session::default();
        for step in steps {
            session.take(step);
        }
        session
    }

    fn new_tab(&mut self) -> Tab {
        let n = self.made;
        Tab::new(&format!("tab{n}"), "", &format!("pane{n}"), &self.new_terminal())
    }

    fn new_terminal(&mut self) -> String {
        let address = format!("t{}", self.made);
        self.made += 1;
        self.terminals.insert(address.clone());
        address
    }

    fn take(&mut self, step: Step) {
        let id = format!("space{}", self.made);
        match step {
            Step::AddSpace => {
                let tab = self.new_tab();
                self.model.add_space(&id, "", "/work", tab);
            }
            Step::AddSpaceUnshown => {
                let tab = self.new_tab();
                self.model.add_space_unshown(&id, "", "/work", tab);
            }
            _ if self.model.spaces.is_empty() => {}
            _ => self.arrange(step),
        }
    }

    /// Takes a step that needs a space to act on.
    fn arrange(&mut self, step: Step) {
        let panes = pane_ids(&self.model);
        let needs_pane =
            !matches!(step, Step::AddTab(_) | Step::AddTabUnselected(_) | Step::RemoveSpace(_) | Step::MoveSpace(..));
        if needs_pane && panes.is_empty() {
            return;
        }
        let pane = |index: Index| index.get(&panes).clone();
        let tab = |model: &Model, index: Index| model.tab_of(index.get(&panes)).unwrap().id.clone();
        let space = |model: &Model, index: Index| index.get(&model.spaces).id.clone();
        match step {
            Step::AddSpace | Step::AddSpaceUnshown => {}
            Step::AddTab(at) => {
                let (space, tab) = (space(&self.model, at), self.new_tab());
                self.model.add_tab(&space, tab);
            }
            Step::AddTabUnselected(at) => {
                let (space, tab) = (space(&self.model, at), self.new_tab());
                self.model.add_tab_unselected(&space, tab);
            }
            Step::Split(at, axis) => {
                let id = format!("pane{}", self.made);
                let address = self.new_terminal();
                self.model.split(&pane(at), axis, &id, &address);
            }
            Step::MovePane(source, target, edge) => {
                self.model.move_pane(&pane(source), &pane(target), edge);
            }
            Step::SwapPanes(a, b) => {
                // It refuses a pane of another tab, which changes nothing.
                self.model.swap_panes(&pane(a), &pane(b)).ok();
            }
            Step::RemovePane(at) => {
                let closed = self.model.address_of(&pane(at)).unwrap();
                self.model.remove_pane(&pane(at));
                self.terminals.remove(&closed);
            }
            Step::RemoveTab(at) => {
                let id = tab(&self.model, at);
                let closed = self.model.remove_tab(&id);
                self.terminals.retain(|address| !closed.contains(address));
            }
            Step::RemoveSpace(at) => {
                let id = space(&self.model, at);
                let closed = self.model.remove_space(&id);
                self.terminals.retain(|address| !closed.contains(address));
            }
            Step::ToggleZoom(at) => {
                self.model.toggle_zoom(&pane(at));
            }
            Step::FocusPane(at) => {
                self.model.focus_pane(&pane(at));
            }
            Step::SelectTab(at) => {
                let id = tab(&self.model, at);
                self.model.select_tab(&id);
            }
            Step::Settle(at) => {
                let id = tab(&self.model, at);
                self.model.settle(&id, 1);
            }
            Step::Unsettle(at) => {
                let id = tab(&self.model, at);
                self.model.unsettle(&id);
            }
            Step::MoveTab(at, to) => {
                let id = tab(&self.model, at);
                self.model.move_tab(&id, to);
            }
            Step::ShiftTab(at, by) => {
                let id = tab(&self.model, at);
                self.model.shift_tab(&id, by);
            }
            Step::MoveSpace(at, to) => {
                let id = space(&self.model, at);
                self.model.move_space(&id, to);
            }
        }
    }
}

proptest! {
    #[test]
    fn every_terminal_stays_in_one_pane_until_its_pane_closes(steps in steps()) {
        let mut session = Session::default();
        for step in steps {
            // Execute
            session.take(step);

            // Assert
            let mut shown = session.model.all_addresses();
            shown.sort();
            let mut expected: Vec<_> = session.terminals.iter().cloned().collect();
            expected.sort();
            prop_assert_eq!(shown, expected);
        }
    }

    #[test]
    fn a_space_with_tabs_always_has_a_shown_tab_and_a_pane_to_type_in(steps in steps()) {
        let mut session = Session::default();
        for step in steps {
            // Execute
            session.take(step);

            // Assert
            let model = &session.model;
            prop_assert_eq!(model.active.is_some(), !model.spaces.is_empty());
            prop_assert!(model.active.iter().all(|id| model.space(id).is_some()));
            for space in &model.spaces {
                let shows = space.active.as_deref().is_some_and(|id| space.tab(id).is_some());
                prop_assert_eq!(shows, !space.tabs.is_empty(), "{}", space.id);
            }
            for tab in model.tabs() {
                let focused = tab.focused.as_deref().and_then(|id| tab.root.find(id));
                prop_assert!(focused.is_some_and(Node::is_pane), "{} focuses {:?}", tab.id, tab.focused);
                prop_assert!(tab.zoomed.is_none() || tab.zoomed == tab.focused, "{} hides its focused pane", tab.id);
                prop_assert!(tab.zoomed.is_none() || tab.root.panes().len() > 1, "{} zooms its only pane", tab.id);
            }
        }
    }

    #[test]
    fn no_two_nodes_share_an_id_and_no_split_holds_one_pane(steps in steps()) {
        // Execute
        let model = Session::after(steps).model;

        // Assert
        let mut ids = BTreeSet::new();
        for node in model.tabs().flat_map(|tab| tab.root.walk()) {
            prop_assert!(ids.insert(&node.id), "{} is there twice", node.id);
        }
        for split in model.tabs().flat_map(|tab| tab.root.walk().into_iter().skip(1)).filter(|node| node.axis().is_some()) {
            prop_assert!(split.children().len() > 1, "{split:?}");
        }
    }

    #[test]
    fn a_pane_moved_to_an_edge_lands_beside_its_target_on_that_side(
        root in split_tab(1..10),
        (source, target) in any::<(Index, Index)>(),
        edge in select(vec![Edge::Top, Edge::Right, Edge::Bottom, Edge::Left]),
    ) {
        // Setup
        let mut model = Model::default();
        model.add_space("space", "", "", Tab { root, ..Tab::new("tab", "", "p0", "t0") });
        let mut panes = pane_ids(&model);
        let source = panes.remove(source.index(panes.len()));
        let target = target.get(&panes).clone();

        // Execute
        let moved = model.move_pane(&source, &target, Some(edge));

        // Assert
        let tab = model.tab_of(&source).unwrap();
        let parent = tab.root.parent_of(&source).unwrap();
        let at = |id: &str| parent.children().iter().position(|node| node.id == id).unwrap();
        prop_assert!(moved);
        prop_assert_eq!(parent.axis(), Some(if edge.vertical() { Axis::Row } else { Axis::Column }));
        if matches!(edge, Edge::Left | Edge::Top) {
            prop_assert_eq!(at(&source) + 1, at(&target));
        } else {
            prop_assert_eq!(at(&source), at(&target) + 1);
        }
        prop_assert_eq!(tab.focused.as_ref(), Some(&source));
    }

    #[test]
    fn shifting_a_tab_there_and_back_restores_the_order_the_lists_show(
        steps in steps(),
        tab in any::<Index>(),
        by in -7i64..8,
    ) {
        // Setup
        let mut model = Session::after(steps).model;
        if pane_ids(&model).is_empty() {
            return Ok(());
        }
        let id = model.tab_of(tab.get(&pane_ids(&model))).unwrap().id.clone();
        let shown = |model: &Model| {
            let tabs = &model.space_of(&id).unwrap().tabs;
            tabs.iter().filter(|tab| tab.settled.is_none() || tab.id == id).map(|tab| tab.id.clone()).collect::<Vec<_>>()
        };
        let before = shown(&model);

        // Execute
        model.shift_tab(&id, by);
        model.shift_tab(&id, -by);

        // Assert
        prop_assert_eq!(shown(&model), before);
    }

    #[test]
    fn a_moved_space_stays_among_the_spaces_of_its_machine(
        machines in prop::collection::vec(select(vec![None, Some("mac"), Some("pi")]), 1..8),
        space in any::<Index>(),
        to in 0usize..10,
    ) {
        // Setup
        let mut model = Model::default();
        for (n, machine) in machines.iter().enumerate() {
            model.add_space(&format!("space{n}"), "", "", Tab::new(&format!("tab{n}"), "", &format!("pane{n}"), &format!("t{n}")));
            model.spaces[n].machine = machine.map(str::to_owned);
        }
        model.order_spaces();
        let of = |model: &Model| model.spaces.iter().map(|space| space.machine.clone()).collect::<Vec<_>>();
        let blocks = of(&model);
        let moved = space.get(&model.spaces).id.clone();
        let others = |model: &Model| model.spaces.iter().map(|space| space.id.clone()).filter(|id| *id != moved).collect::<Vec<_>>();
        let rest = others(&model);

        // Execute
        let done = model.move_space(&moved, to);

        // Assert
        prop_assert!(done);
        prop_assert_eq!(of(&model), blocks);
        prop_assert_eq!(others(&model), rest);
    }
}
