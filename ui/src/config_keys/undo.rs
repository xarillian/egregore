//! The bar that takes back the last change of a key.
use super::{
    widgets::{named, page_text, reachable, words as text},
    words,
};
use crate::settings::{color, z};
use egregore_client::{KeyChange, KeyChangeKind};
use gpui::*;
use std::time::Duration;

/// How often the line that shows the time left is drawn. Each frame draws the whole window.
const LINE_FPS: f32 = 20.0;

pub(super) struct UndoBar {
    text: String,
    left: Duration,
}

/// The operator pressed Undo.
pub(super) struct Pressed;

impl EventEmitter<Pressed> for UndoBar {}

impl UndoBar {
    pub(super) fn new(change: &KeyChange, left: Duration) -> Self {
        let what = match change.kind {
            KeyChangeKind::Saved => "Saved",
            KeyChangeKind::Removed => "Removed",
        };
        Self { text: format!("{what} the {} key", words::label(&change.name)), left }
    }
}

impl Render for UndoBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let undo = reachable(named("key-undo"))
            .flex_none()
            .cursor_pointer()
            .px(z(10.0))
            .py(z(5.0))
            .bg(color("yellow"))
            .text_color(rgb(0x001a_1a18))
            .font_weight(FontWeight::SEMIBOLD)
            .child("Undo")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Pressed)));
        let time = div().absolute().left_0().bottom_0().h(z(3.0)).bg(color("yellow"));
        let time = time.with_animation(
            "key-undo-time",
            Animation::new(self.left.max(Duration::from_millis(1))).with_max_fps(LINE_FPS),
            |time, gone| time.w(relative(1.0 - gone)),
        );
        let bar = page_text(div())
            .relative()
            .flex()
            .items_center()
            .gap(z(14.0))
            .pt(z(9.0))
            .pr(z(10.0))
            .pb(z(12.0))
            .pl(z(16.0))
            .bg(color("solid"))
            .text_color(color("solid_foreground"))
            .occlude()
            .child(text(self.text.clone()))
            .child(undo)
            .child(time);
        div().absolute().bottom(z(22.0)).left_0().right_0().flex().justify_center().child(bar)
    }
}
