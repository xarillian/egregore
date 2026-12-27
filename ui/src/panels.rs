//! GPUI views that a layout shows by name, as it shows a mod.
use crate::config_panel::ConfigPanel;
use gpui::{AnyView, App, AppContext as _, Window};
use std::path::PathBuf;

/// The config dropdown. No mod folder can take the name, because it holds a colon.
pub const CONFIG: &str = "egregore:config";

/// The space a panel is about: its name and the folder that decides its config, or why it has none.
pub struct Subject {
    pub name: String,
    pub folder: Result<PathBuf, String>,
}

pub fn exists(name: &str) -> bool {
    name == CONFIG
}

/// Returns the panel called `name`, or `None` when the name is a mod's.
pub fn open(name: &str, subject: impl FnOnce() -> Subject, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    exists(name).then(|| cx.new(|cx| ConfigPanel::new(subject(), crate::configs::machine_path(), window, cx)).into())
}
