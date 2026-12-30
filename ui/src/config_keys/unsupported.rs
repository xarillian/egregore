//! egregore's daemon runs on Unix only, so there are no keys to show.
use gpui::*;

pub(crate) struct ConfigKeys;

impl ConfigKeys {
    pub(crate) fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self
    }

    pub(crate) fn needs_key(&self) -> bool {
        false
    }

    pub(crate) fn asks(&self) -> bool {
        false
    }

    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub(crate) fn layers(&self) -> Vec<AnyElement> {
        Vec::new()
    }
}

impl Render for ConfigKeys {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child("egregore's daemon does not run on this system.")
    }
}
