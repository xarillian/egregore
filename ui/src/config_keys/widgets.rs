//! The buttons and boxes of the keys, as the mods of the shipped layout draw theirs.
use crate::{
    settings::{color, get, z},
    terminal::find_input_style,
};
use egregore_client::Password;
use gpui::*;
use gpui_base::input::{Input, InputEditorStyle, InputState};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Look {
    Main,
    Plain,
}

/// Whether a button can be pressed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pressable {
    Yes,
    /// The daemon works on an order.
    Busy,
}

/// Sets the font of the page, which the native parts do not inherit from a mod.
pub(super) fn page_text<E: Styled>(element: E) -> E {
    element
        .font_family(get().ui_font_family.clone())
        .text_size(z(15.0))
        .line_height(relative(1.4))
        .text_color(color("foreground"))
}

pub(super) fn code<E: Styled>(element: E) -> E {
    element.font_family(get().font_family.clone()).text_size(z(13.5))
}

/// Names an element, so that tests find it on screen.
pub(super) fn named(id: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    div().id(id.clone()).debug_selector(move || id.to_string())
}

/// Draws `text`, which tests find on screen by the text itself.
pub(super) fn words(text: impl Into<SharedString>) -> Div {
    let text = text.into();
    let drawn = text.clone();
    div().debug_selector(move || drawn.to_string()).child(text)
}

/// Has Tab reach `element`, which shows the keyboard as the buttons of the Config page do.
pub(super) fn reachable(element: Stateful<Div>) -> Stateful<Div> {
    element.role(Role::Button).tab_index(0).focus_visible(|style| style.bg(color("ring")))
}

pub(super) fn button(
    id: impl Into<SharedString>,
    text: &'static str,
    look: Look,
    pressable: Pressable,
    on_press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let button = reachable(named(id)).flex_none().flex().items_center().px(z(10.0)).py(z(5.0)).child(text);
    match look {
        Look::Main => {
            let button =
                button.bg(color("solid")).text_color(color("solid_foreground")).font_weight(FontWeight::SEMIBOLD);
            pressed(button, pressable, |style| style.opacity(0.86), on_press)
        }
        Look::Plain => pressed(button.bg(color("raised")), pressable, |style| style.bg(color("hover")), on_press),
    }
}

/// Has a press of `button` call `on_press`, or fades the button while it cannot be pressed.
pub(super) fn pressed(
    button: Stateful<Div>,
    pressable: Pressable,
    hover: impl FnOnce(StyleRefinement) -> StyleRefinement,
    on_press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    match pressable {
        Pressable::Busy => button.opacity(0.35),
        Pressable::Yes => button.cursor_pointer().hover(hover).on_click(on_press),
    }
}

/// Says on hover what a word or an icon stands for.
pub(super) struct Hint(pub(super) SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        page_text(div())
            .text_size(z(13.0))
            .px(z(8.0))
            .py(z(4.0))
            .bg(color("popover"))
            .border_1()
            .border_color(color("foreground"))
            .child(self.0.clone())
    }
}

/// Makes a box that hides what is typed. Each request and each try gets a box of its own, because a box keeps what was
/// typed in it for undo.
pub(super) fn hidden_box(placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let style = InputEditorStyle { background: color("raised"), ..find_input_style() };
    cx.new(|cx| {
        let mut state = InputState::new(window, cx).masked(true).placeholder(placeholder).context_menu(false);
        state.set_editor_style(style);
        state
    })
}

/// Returns what is typed in `state`, or `None` while that is nothing.
pub(super) fn typed_in(state: &Entity<InputState>, cx: &App) -> Option<Password> {
    let typed = state.read(cx).value().to_string();
    (!typed.trim().is_empty()).then(|| Password::new(typed))
}

pub(super) fn field(id: &'static str, label: &str, state: &Entity<InputState>) -> Stateful<Div> {
    named(id)
        .aria_label(label.to_owned())
        .flex_1()
        .min_w_0()
        .h(z(35.0))
        .px(z(10.0))
        .flex()
        .items_center()
        .bg(color("raised"))
        .cursor_text()
        .child(Input::new(state))
}

/// A reason that something failed, beside a red edge.
pub(super) fn alert(text: impl Into<SharedString>) -> Div {
    words(text).border_l(z(6.0)).border_color(color("red")).px(z(14.0)).py(z(8.0)).bg(color("raised"))
}
