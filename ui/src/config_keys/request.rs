//! The request that takes over the window until the operator unlocks a password manager or skips it.
use super::widgets::{Look, Pressable, alert, button, field, hidden_box, named, page_text, typed_in, words};
use crate::settings::{color, z};
use egregore_client::{Password, PasswordManager};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_base::input::{InputEvent, InputState};

/// What the operator answers.
pub(super) enum Answer {
    Unlock,
    Skip,
}

type Band = (&'static [u8], &'static str);

const BANNER_WIDTH: f32 = 3000.0;
const BANNER_HEIGHT: f32 = 118.0;
const INK: Band = (include_bytes!("../../defaults/mods/sheet-pane/banner/ink.svg"), "foreground");
const RED: Band = (include_bytes!("../../defaults/mods/sheet-pane/banner/red.svg"), "red");
const YELLOW: Band = (include_bytes!("../../defaults/mods/sheet-pane/banner/yellow.svg"), "yellow");
const BLUE: Band = (include_bytes!("../../defaults/mods/sheet-pane/banner/blue.svg"), "blue");
const NAME: Band = (include_bytes!("../../defaults/mods/sheet-pane/banner/name.svg"), "foreground");

const FIELD_LABEL: &str = "Master password";
/// 1Password asks in its own window, so there is nothing to type here.
const APPROVAL: &str = "1Password asks you to approve this.";

/// The box to type in.
struct Typed {
    state: Entity<InputState>,
    _enter: Subscription,
}

pub(super) struct UnlockRequest {
    manager: PasswordManager,
    bands: Vec<Band>,
    /// A line for each key that the password manager holds.
    needs: Vec<String>,
    /// What stops without them.
    skipped: String,
    typed: Option<Typed>,
    unlock: FocusHandle,
    skip: FocusHandle,
    refusal: Option<String>,
    pressable: Pressable,
    _keys: Subscription,
}

impl EventEmitter<Answer> for UnlockRequest {}

impl UnlockRequest {
    pub(super) fn new(manager: PasswordManager, polls: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut bands = vec![INK, RED];
        bands.extend(polls.then_some(YELLOW));
        bands.extend([BLUE, NAME]);
        let this = cx.weak_entity();
        // The keys come here before any binding or mod gets them.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            // A request that closed keeps no keys.
            drop(this.update(cx, |this, cx| this.keep_keyboard(&event.keystroke, window, cx)));
        });
        let mut request = Self {
            manager,
            bands,
            needs: Vec::new(),
            skipped: String::new(),
            typed: None,
            unlock: cx.focus_handle().tab_stop(true),
            skip: cx.focus_handle().tab_stop(true),
            refusal: None,
            pressable: Pressable::Yes,
            _keys: keys,
        };
        request.clear(window, cx);
        request
    }

    pub(super) fn show(&mut self, needs: Vec<String>, skipped: String, cx: &mut Context<Self>) {
        self.needs = needs;
        self.skipped = skipped;
        cx.notify();
    }

    /// Asks for the password once more. Without a `failure`, the password manager did not accept the last one.
    pub(super) fn ask_again(&mut self, failure: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.refusal = Some(failure.unwrap_or_else(|| format!("{} did not accept this password.", self.manager)));
        self.pressable = Pressable::Yes;
        self.clear(window, cx);
        cx.notify();
    }

    /// Returns what is typed, which is nothing for 1Password.
    pub(super) fn typed(&self, cx: &App) -> Password {
        let typed = self.typed.as_ref().and_then(|typed| typed_in(&typed.state, cx));
        typed.unwrap_or_else(|| Password::new(String::new()))
    }

    /// Forgets what was typed, and gives the first control the keyboard.
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.manager == PasswordManager::Bitwarden {
            let state = hidden_box("", window, cx);
            let enter = cx.subscribe(&state, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.unlock(cx);
                }
            });
            self.typed = Some(Typed { state, _enter: enter });
        }
        if let Some(first) = self.controls(cx).first() {
            first.focus(window, cx);
        }
    }

    /// Returns what can have the keyboard, in the order of Tab.
    fn controls(&self, cx: &App) -> Vec<FocusHandle> {
        let typed = self.typed.iter().map(|typed| typed.state.read(cx).focus_handle(cx));
        typed.chain([self.unlock.clone(), self.skip.clone()]).collect()
    }

    /// Gives the first control the keyboard unless one of them has it.
    fn hold_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self.controls(cx);
        if let Some(first) = controls.first()
            && !controls.iter().any(|control| control.is_focused(window))
        {
            first.focus(window, cx);
        }
    }

    /// Takes the keyboard back from what got it behind the request, and keeps Tab inside.
    fn keep_keyboard(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self.controls(cx);
        let next = match controls.iter().position(|control| control.is_focused(window)) {
            None => 0,
            Some(at) if key.key == "tab" => {
                let step = if key.modifiers.shift { controls.len() - 1 } else { 1 };
                (at + step) % controls.len()
            }
            Some(_) => return,
        };
        controls[next].focus(window, cx);
        cx.stop_propagation();
    }

    fn unlock(&mut self, cx: &mut Context<Self>) {
        let is_blank = self.typed.as_ref().is_some_and(|typed| typed_in(&typed.state, cx).is_none());
        if !is_blank {
            self.answer(Answer::Unlock, cx);
        }
    }

    fn answer(&mut self, answer: Answer, cx: &mut Context<Self>) {
        if self.pressable == Pressable::Busy {
            return;
        }
        self.pressable = Pressable::Busy;
        self.refusal = None;
        cx.emit(answer);
        cx.notify();
    }

    fn banner(&self) -> Div {
        let layers = self.bands.iter().map(|(shape, name)| {
            let layer = svg().data(shape).absolute().top_0().left_0();
            layer.w(z(BANNER_WIDTH)).h(z(BANNER_HEIGHT)).text_color(color(name))
        });
        div().relative().flex_none().w_full().h(z(BANNER_HEIGHT)).overflow_hidden().children(layers)
    }

    fn controls_row(&self, cx: &mut Context<Self>) -> Div {
        let unlock = cx.listener(|this, _, _, cx| this.unlock(cx));
        let unlock = button("unlock-go", "Unlock", Look::Main, self.pressable, unlock).track_focus(&self.unlock);
        let skip = cx.listener(|this, _, _, cx| this.answer(Answer::Skip, cx));
        let skip = button("unlock-skip", "Skip", Look::Plain, self.pressable, skip).track_focus(&self.skip);
        div()
            .flex()
            .gap(z(6.0))
            .children(self.typed.iter().map(|typed| field("unlock-text", FIELD_LABEL, &typed.state)))
            .child(unlock)
            .child(skip)
    }
}

impl Render for UnlockRequest {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // An input method writes to what has the keyboard when the frame is painted.
        self.hold_keyboard(window, cx);
        let viewport = window.viewport_size();
        let title = words(format!("Unlock {}", self.manager)).text_size(z(30.0)).font_weight(FontWeight::BOLD);
        let ask = if self.typed.is_some() { FIELD_LABEL } else { APPROVAL };
        let form = div()
            .flex()
            .flex_col()
            .w(z(560.0).min(viewport.width - z(48.0)))
            .mx_auto()
            .mt(viewport.height * 0.12)
            .mb(z(40.0))
            .child(title.mb(z(10.0)))
            .children(self.needs.iter().map(|need| words(need.clone()).mb(z(4.0))))
            .child(words(ask).mt(z(24.0)).mb(z(6.0)).font_weight(FontWeight::MEDIUM))
            .child(self.controls_row(cx))
            .children(self.refusal.iter().map(|refusal| alert(refusal.clone()).mt(z(10.0))))
            .when(!self.needs.is_empty(), |form| {
                form.child(words(self.skipped.clone()).mt(z(16.0)).text_color(color("muted")))
            });
        page_text(named("unlock"))
            .absolute()
            .top_0()
            .left_0()
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .bg(color("background"))
            .occlude()
            .child(self.banner())
            .child(form)
    }
}
