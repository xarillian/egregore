//! The terminals that mods draw inside their own views, with `Terminal` of the `egregore` module.
//!
//! A component only registers what it draws. The window attaches the terminal at its next `sync`, because a draw may
//! not change what the window shows.

use super::{Request, request};
use crate::terminal::TerminalView;
use gpui::{
    AnyElement, App, ElementId, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _, WeakEntity,
    Window, div,
};
use herdr_shell::{ComponentArgs, HostValue};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

thread_local! {
    /// What the loaded copies draw now, by copy and element id.
    static EMBEDDED: RefCell<BTreeMap<(u64, String), Embedded>> = const { RefCell::new(BTreeMap::new()) };
    static ELEMENT_SEQ: Cell<u64> = const { Cell::new(0) };
}

struct Embedded {
    /// The element that registered it.
    element: u64,
    address: String,
    /// The view the window attached for it.
    view: Option<WeakEntity<TerminalView>>,
}

/// Registers a terminal while its element is drawn: element state is dropped after the first frame without the element.
struct DrawnTerminal {
    element: u64,
    key: (u64, String),
}

impl DrawnTerminal {
    fn new(copy: u64, id: &str) -> Self {
        let element = ELEMENT_SEQ.get() + 1;
        ELEMENT_SEQ.set(element);
        Self { element, key: (copy, id.to_owned()) }
    }

    /// Registers `address`, and asks the window to attach it when it is new or replaces another.
    fn show(&self, address: &str) {
        let changed = EMBEDDED.with_borrow_mut(|embedded| match embedded.get_mut(&self.key) {
            Some(shown) if shown.address == address => {
                shown.element = self.element;
                false
            }
            _ => {
                let shown = Embedded { element: self.element, address: address.to_owned(), view: None };
                embedded.insert(self.key.clone(), shown);
                true
            }
        });
        if changed {
            request(Request::Sync);
        }
    }
}

impl Drop for DrawnTerminal {
    fn drop(&mut self) {
        // An element that took this one's place in the same frame has registered already.
        let own = |shown: &mut Embedded| shown.element == self.element;
        let gone = EMBEDDED.with_borrow_mut(|embedded| match embedded.get_mut(&self.key).map(own) {
            Some(true) => embedded.remove(&self.key).is_some(),
            _ => false,
        });
        if gone {
            request(Request::Sync);
        }
    }
}

/// Builds the `Terminal` component of the copy: the live terminal of its `terminal` prop, or nothing until the window
/// has attached it.
pub(super) fn terminal_component(
    copy: u64,
) -> impl for<'a> Fn(ComponentArgs<'a>, &mut Window, &mut App) -> AnyElement + 'static {
    move |args, window, cx| {
        let Some(address) = args.props().get("terminal").and_then(HostValue::as_str) else {
            return div().into_any_element();
        };
        let id = args.id();
        let state_id = ElementId::NamedInteger(SharedString::from(id.to_owned()), copy);
        let drawn = window.use_keyed_state(state_id, cx, |_, _| DrawnTerminal::new(copy, id));
        drawn.read(cx).show(address);
        let view = EMBEDDED.with_borrow(|embedded| embedded.get(&(copy, id.to_owned()))?.view.as_ref()?.upgrade());
        let terminal = view.map(|view| crate::window::shown_terminal(&view, cx));
        div().size_full().children(terminal).into_any_element()
    }
}

/// Returns the terminals that the copy draws now: each element's id and address.
pub(crate) fn embedded_terminals(copy: u64) -> Vec<(String, String)> {
    EMBEDDED.with_borrow(|embedded| {
        let own = embedded.iter().filter(|((owner, _), _)| *owner == copy);
        own.map(|((_, id), shown)| (id.clone(), shown.address.clone())).collect()
    })
}

/// Gives the element `id` of the copy the view to draw. Returns whether it drew another one or none before.
pub(crate) fn set_embedded_view(copy: u64, id: &str, view: &Entity<TerminalView>) -> bool {
    EMBEDDED.with_borrow_mut(|embedded| {
        let Some(shown) = embedded.get_mut(&(copy, id.to_owned())) else { return false };
        let before = shown.view.replace(view.downgrade());
        before.is_none_or(|before| before.entity_id() != view.entity_id())
    })
}

/// Drops the terminals of an unloaded copy.
pub(super) fn forget_embedded(copy: u64) {
    let dropped = EMBEDDED.with_borrow_mut(|embedded| {
        let before = embedded.len();
        embedded.retain(|(owner, _), _| *owner != copy);
        embedded.len() != before
    });
    if dropped {
        request(Request::Sync);
    }
}
