//! The rows of the Keys page: where each key is kept and who needs it, never the key itself.
use super::{
    state::ConfigKeys,
    widgets::{Hint, Look, Pressable, alert, button, code, field, named, page_text, words as text},
    words::{self, Kept},
};
use crate::{
    daemon::{Failure, NOT_RUNNING},
    settings::{color, z},
};
use egregore_client::{KeyPage, KeyRow};
use gpui::prelude::FluentBuilder as _;
use gpui::*;

const X: &[u8] = include_bytes!("../../defaults/mods/config/x.svg");

/// Returns why the page has no rows.
fn unread(failure: &Failure) -> String {
    match failure.reason() {
        NOT_RUNNING => "egregore is not running, so its keys cannot be shown.".to_owned(),
        reason => reason.to_owned(),
    }
}

fn small(words: impl Into<SharedString>) -> Div {
    text(words).text_size(z(13.0)).text_color(color("muted"))
}

/// Returns the name of the key, a red square when it is missing or locked, and who needs it.
fn name(page: &KeyPage, row: &KeyRow) -> Div {
    let id = format!("key-{}", row.name);
    let variable = SharedString::from(row.name.clone());
    let mark = named(format!("{id}-mark")).size(z(10.0)).flex_none().bg(color("red"));
    let label = named(id)
        .flex()
        .items_center()
        .gap(z(8.0))
        .tooltip(move |_, cx| cx.new(|_| Hint(variable.clone())).into())
        .when(row.state.is_wanting(), |label| label.child(mark))
        .child(text(words::label(&row.name).to_owned()));
    let projects = words::projects(page, row);
    div()
        .w(z(200.0))
        .flex_none()
        .child(div().flex().child(label))
        .when(!projects.is_empty(), |name| name.child(small(projects.join(", "))))
}

impl ConfigKeys {
    const fn pressable(&self) -> Pressable {
        if self.is_changing { Pressable::Busy } else { Pressable::Yes }
    }

    fn row(&self, page: &KeyPage, row: &KeyRow, cx: &mut Context<Self>) -> Div {
        let is_open = self.form.as_ref().is_some_and(|form| form.name == row.name);
        let value = if is_open { self.form_of(row, cx) } else { self.kept(row, cx) };
        let refusal = self.refused.as_ref().filter(|(name, _)| *name == row.name).map(|(_, reason)| reason.clone());
        let value = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(z(4.0))
            .child(value)
            .children(words::override_note(row).map(small))
            .children(row.failure.clone().map(small))
            .children(refusal.map(alert));
        let last = div().w(z(30.0)).flex_none();
        let last = if is_open || !words::is_stored(row) { last } else { last.child(self.remove_button(row, cx)) };
        div()
            .flex()
            .items_center()
            .gap(z(16.0))
            .w_full()
            .max_w(z(860.0))
            .min_h(z(52.0))
            .py(z(9.0))
            .border_b_1()
            .border_color(color("border"))
            .child(name(page, row))
            .child(value)
            .child(last)
    }

    /// Returns where the key is kept, and what can be done with it.
    fn kept(&self, row: &KeyRow, cx: &mut Context<Self>) -> Div {
        let id = |what: &str| format!("key-{}-{what}", row.name);
        let source = row.source.as_ref().map(|source| match words::kept(source) {
            Kept::Words(place) => text(place),
            Kept::Reference(reference) => code(text(reference)).min_w_0(),
        });
        let unlock = words::locked_in(row).map(|manager| {
            button(id("unlock"), "Unlock", Look::Plain, self.pressable()).when(!self.is_changing, |button| {
                button.on_click(cx.listener(move |this, _, window, cx| this.unlock(manager, window, cx)))
            })
        });
        let does = if row.source.is_some() { "Replace" } else { "Add" };
        let name = row.name.clone();
        let change = button(id("change"), does, Look::Plain, self.pressable())
            .aria_label(format!("{does} {} key", words::label(&row.name)))
            .when(!self.is_changing, |button| {
                button.on_click(cx.listener(move |this, _, window, cx| this.open_form(name.clone(), window, cx)))
            });
        div().flex().items_center().gap(z(8.0)).children(source).children(unlock).child(change)
    }

    fn form_of(&self, row: &KeyRow, cx: &mut Context<Self>) -> Div {
        let label = format!("{} key", words::label(&row.name));
        let typed = self.form.iter().map(|form| field("key-text", &label, &form.typed));
        let save = button("key-save", "Save", Look::Main, self.pressable())
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let cancel = button("key-cancel", "Cancel", Look::Plain, self.pressable())
            .when(!self.is_changing, |button| button.on_click(cx.listener(|this, _, _, cx| this.close_form(cx))));
        div()
            .flex()
            .gap(z(6.0))
            .w_full()
            .max_w(z(520.0))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !this.is_changing {
                    this.close_form(cx);
                    cx.stop_propagation();
                }
            }))
            .children(typed)
            .child(save)
            .child(cancel)
    }

    fn remove_button(&self, row: &KeyRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let name = row.name.clone();
        named(format!("key-{name}-remove"))
            .role(Role::Button)
            .aria_label(format!("Remove {} key", words::label(&name)))
            .tooltip(|_, cx| cx.new(|_| Hint("Remove".into())).into())
            .p(z(6.0))
            .child(svg().data(X).size(z(18.0)).text_color(color("muted")))
            .when(self.is_changing, |button| button.opacity(0.35))
            .when(!self.is_changing, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(color("hover")))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(name.clone(), cx)))
            })
    }
}

impl Render for ConfigKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = page_text(named("keys")).w_full().flex().flex_col();
        match &self.read {
            Ok(keys) => page.children(keys.rows.iter().map(|row| self.row(keys, row, cx))),
            Err(failure) => page.child(text(unread(failure)).text_color(color("muted"))),
        }
    }
}
