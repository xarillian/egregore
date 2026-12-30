//! The config of a space: each setting in force, and the control that changes it.
use crate::{
    configs::{self, Files},
    panels::Subject,
    settings::{color as c, z},
};
use egregore_config::{
    schema::{Fallback, Field},
    settings::SettingsFile,
    subscription,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_base::input::{Input, InputEvent, InputState};
use std::path::{Path, PathBuf};

pub struct ConfigPanel {
    name: String,
    /// `None` until the files are read.
    files: Option<Files>,
    open: Option<Open>,
    _watch: Option<subscription::Subscription>,
    _changes: Task<()>,
}

/// The setting being changed.
struct Open {
    path: PathBuf,
    key: String,
    /// What the file held when the control was last filled.
    text: String,
    /// `None` for a setting with fixed values.
    input: Option<(Entity<InputState>, Subscription)>,
    error: Option<String>,
}

impl ConfigPanel {
    pub fn new(
        subject: Subject,
        machine: Result<PathBuf, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (changed, changes) = async_channel::unbounded();
        let watch = subject.folder.and_then(|folder| {
            configs::watch(&folder, &machine?, move |files| {
                // The panel is closed when the send fails.
                let _ = changed.try_send(files);
            })
        });
        let (watch, files) = match watch {
            Ok(watch) => (Some(watch), None),
            Err(error) => (None, Some(Err(error))),
        };
        let changes = cx.spawn_in(window, async move |this, cx| {
            while let Ok(files) = changes.recv().await {
                if this.update_in(cx, |this, window, cx| this.show(files, window, cx)).is_err() {
                    return;
                }
            }
        });
        Self { name: subject.name, files, open: None, _watch: watch, _changes: changes }
    }

    fn show(&mut self, files: Files, window: &mut Window, cx: &mut Context<Self>) {
        self.files = Some(files);
        let now = self.open.as_ref().and_then(|open| Some(self.field(&open.path, &open.key)?.1.text()));
        match (&mut self.open, now) {
            (Some(open), Some(now)) if open.text != now => {
                if let Some((input, _)) = &open.input {
                    input.update(cx, |input, cx| input.set_value(now.clone(), window, cx));
                }
                open.text = now;
                open.error = None;
            }
            (open, None) => *open = None,
            _ => {}
        }
        cx.notify();
    }

    fn field(&self, path: &Path, key: &str) -> Option<(&SettingsFile, &Field)> {
        let settings = self.files.as_ref()?.as_ref().ok()?.iter().find(|settings| settings.path == path)?;
        Some((settings, settings.fields.iter().find(|field| field.setting.key == key)?))
    }

    fn toggle(&mut self, path: &Path, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.open.take().is_some_and(|open| open.path == path && open.key == key) {
            return;
        }
        let Some((_, field)) = self.field(path, key) else { return };
        let text = field.text();
        let input = field.choices().is_empty().then(|| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(text.clone()));
            input.update(cx, |input, cx| input.focus(window, cx));
            let enter = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let typed = input.read(cx).value().to_string();
                    this.save(Some(&typed), cx);
                }
            });
            (input, enter)
        });
        self.open = Some(Open { path: path.to_owned(), key: key.to_owned(), text, input, error: None });
    }

    /// Writes `text` to the open setting, or removes it from the file for `None`.
    fn save(&mut self, text: Option<&str>, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some((settings, field)) = self.field(&open.path, &open.key) else { return };
        let saved = settings.set(field, text);
        match (saved, &mut self.open) {
            (Err(error), Some(open)) => open.error = Some(error.to_string()),
            _ => self.open = None,
        }
        cx.notify();
    }

    fn render_file(&self, settings: &SettingsFile, cx: &mut Context<Self>) -> impl IntoElement {
        let path = settings.path.to_string_lossy();
        let home = crate::mods::home();
        let shown = settings
            .path
            .strip_prefix(&home)
            .map_or_else(|_| path.to_string(), |below| format!("~/{}", below.display()));
        div()
            .flex()
            .flex_col()
            .child(div().px(z(10.0)).pt(z(10.0)).pb(z(4.0)).text_size(z(11.0)).text_color(c("muted")).child(shown))
            .children(settings.fields.iter().map(|field| self.render_field(&settings.path, field, cx)))
    }

    fn render_field(&self, path: &Path, field: &Field, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let key = field.setting.key.clone();
        let open = self.open.as_ref().filter(|open| open.path == path && open.key == key);
        let row = div()
            .id(SharedString::from(format!("{}#{key}", path.display())))
            .flex()
            .gap(z(12.0))
            .px(z(10.0))
            .py(z(4.0))
            .cursor_pointer()
            .hover(|row| row.bg(c("hover")))
            .on_click(cx.listener({
                let (path, key) = (path.to_owned(), key.clone());
                move |this, _, window, cx| this.toggle(&path, &key, window, cx)
            }))
            .child(div().flex_1().min_w_0().truncate().child(key))
            .child(
                div()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_color(if field.is_set() { c("foreground") } else { c("dim") })
                    .child(field.text()),
            )
            .children(field.is_inherited().then(|| div().text_color(c("muted")).child("From Global")));
        div().flex().flex_col().child(row).when_some(open, |d, open| d.child(self.render_control(open, field, cx)))
    }

    fn render_control(&self, open: &Open, field: &Field, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choice = |label: String, text: Option<String>, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("choice-{label}")))
                .px(z(8.0))
                .py(z(3.0))
                .border_1()
                .border_color(c("border"))
                .cursor_pointer()
                .hover(|d| d.bg(c("hover")))
                .when(text.as_ref() == Some(&open.text), |d| d.bg(c("selected")))
                .on_click(cx.listener(move |this, _, _, cx| this.save(text.as_deref(), cx)))
                .child(label)
        };
        let choices: Vec<_> = field.choices().into_iter().map(|value| choice(value.clone(), Some(value), cx)).collect();
        let reset = field.is_set().then(|| choice(reset_label(field).into(), None, cx));
        div()
            .flex()
            .flex_col()
            .gap(z(6.0))
            .px(z(10.0))
            .pt(z(2.0))
            .pb(z(10.0))
            .children(field.doc.description.clone().map(|about| div().text_color(c("muted")).child(about)))
            .children(open.input.as_ref().map(|(input, _)| {
                div().h(z(28.0)).px(z(6.0)).border_1().border_color(c("border")).child(Input::new(input))
            }))
            .child(div().flex().flex_wrap().gap(z(6.0)).children(choices).children(reset))
            .children(open.error.clone().map(|error| div().text_color(c("blocked")).child(error)))
    }
}

/// Returns the label of the control that removes `field` from its file.
fn reset_label(field: &Field) -> &'static str {
    match field.fallback {
        Fallback::Defaults => "Use Global's",
        Fallback::Egregore => "Use the default",
    }
}

impl Render for ConfigPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |text: &str, color: &str| div().p(z(10.0)).text_color(c(color)).child(text.to_owned());
        let body = match &self.files {
            None => note("Reading the config…", "muted").into_any_element(),
            Some(Err(error)) => note(error, "blocked").into_any_element(),
            Some(Ok(files)) if files.is_empty() => {
                note("egregore has no config on this computer.", "muted").into_any_element()
            }
            Some(Ok(files)) => {
                let files: Vec<_> =
                    files.iter().map(|settings| self.render_file(settings, cx).into_any_element()).collect();
                div().flex().flex_col().children(files).into_any_element()
            }
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .text_size(z(12.5))
            .text_color(c("foreground"))
            .child(
                div().px(z(10.0)).pt(z(10.0)).font_weight(FontWeight::SEMIBOLD).child(format!("Config: {}", self.name)),
            )
            .child(div().id("config-settings").flex_1().min_h_0().overflow_y_scroll().pb(z(6.0)).child(body))
    }
}

#[cfg(test)]
mod tests;
