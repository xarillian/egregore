//! Reads the maintainer's keys as actions, which depend on what the interface shows.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::model::{Action, Model, Phase, Prompt, Screen, Scroll};
use crate::queue::Kind;

/// What the maintainer does to start a paused daemon, as the log's `paused` line says it.
pub(crate) const TO_POLL: &str = "hit r to begin polling";

/// Returns the action `key` stands for in `model`'s current state, if any.
pub(crate) fn action(model: &Model, key: KeyEvent) -> Option<Action> {
    let interrupt = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
    match &model.prompt {
        Prompt::ConfirmStop if interrupt || key.code == KeyCode::Char('q') => return Some(Action::Stop),
        Prompt::ConfirmStop => return Some(Action::Cancel),
        _ if interrupt => return Some(Action::AskStop),
        Prompt::Writing(_) => return writing(key.code),
        Prompt::None => {}
    }
    if model.phase != Phase::Running {
        return (key.code == KeyCode::Char('q')).then_some(Action::AskStop);
    }
    if model.screen == Screen::Config {
        return config_view(key.code);
    }
    if let Some(way) = scroll(key.code) {
        return Some(Action::Scroll(way));
    }
    match (model.open, key.code) {
        (Some(_), KeyCode::Esc) => Some(Action::Back),
        (Some(Kind::Decision), KeyCode::Char('t')) => Some(Action::Write),
        (Some(Kind::Decision), KeyCode::Char(digit @ '1'..='9')) => {
            digit.to_digit(10).and_then(|n| usize::try_from(n).ok()).map(Action::Choose)
        }
        (Some(Kind::Approval | Kind::SpecReview), KeyCode::Char('y')) => Some(Action::Approve),
        (Some(Kind::Approval), KeyCode::Char('n')) => Some(Action::Refuse),
        (Some(Kind::SpecReview), KeyCode::Char('e')) => Some(Action::Revise),
        (None, KeyCode::Char('p')) => Some(Action::Pause),
        (None, KeyCode::Char('r')) => Some(Action::Resume),
        (None, KeyCode::Char('d')) => Some(Action::Open(Kind::Decision)),
        (None, KeyCode::Char('a')) => Some(Action::Open(Kind::Approval)),
        (None, KeyCode::Char('s')) => Some(Action::Open(Kind::SpecReview)),
        (None, KeyCode::Char('c')) => Some(Action::ShowConfig),
        (None, KeyCode::Char('q')) => Some(Action::AskStop),
        _ => None,
    }
}

fn config_view(code: KeyCode) -> Option<Action> {
    if let Some(way) = scroll(code) {
        return Some(Action::Scroll(way));
    }
    [KeyCode::Char('c'), KeyCode::Char('q'), KeyCode::Esc].contains(&code).then_some(Action::HideConfig)
}

fn scroll(code: KeyCode) -> Option<Scroll> {
    [
        (KeyCode::Up, Scroll::Up),
        (KeyCode::Char('k'), Scroll::Up),
        (KeyCode::Down, Scroll::Down),
        (KeyCode::Char('j'), Scroll::Down),
    ]
    .into_iter()
    .find_map(|(key, way)| (key == code).then_some(way))
}

fn writing(code: KeyCode) -> Option<Action> {
    if let KeyCode::Char(character) = code {
        return Some(Action::Type(character));
    }
    [(KeyCode::Backspace, Action::Erase), (KeyCode::Enter, Action::Submit), (KeyCode::Esc, Action::Cancel)]
        .into_iter()
        .find_map(|(key, action)| (key == code).then_some(action))
}

/// Columns the widest line of key hints takes: "r resume  a s d answer  ↑ ↓ k j log  c config  q quit". A layout
/// keeps this much room on one row, since the hints never wrap.
pub(crate) const HINTS_WIDTH: u16 = 53;

/// Returns the key hints for the bottom line: each key and what it does.
pub(crate) fn hints(model: &Model) -> Vec<(&'static str, &'static str)> {
    if model.phase != Phase::Running {
        return vec![("q", "quit")];
    }
    if model.screen == Screen::Config {
        return vec![("↑ ↓ k j", "scroll"), ("c", "back")];
    }
    match model.open {
        Some(Kind::Decision) => vec![("1-9", "answer"), ("t", "write"), ("esc", "back")],
        Some(Kind::Approval) => vec![("y", "approve"), ("n", "refuse"), ("esc", "back")],
        Some(Kind::SpecReview) => vec![("y", "approve"), ("e", "revise"), ("esc", "back")],
        None => {
            let pause = if model.polling == egregore_domain::ports::DaemonPollingState::Polling {
                ("p", "pause")
            } else {
                ("r", "resume")
            };
            vec![pause, ("a s d", "answer"), ("↑ ↓ k j", "log"), ("c", "config"), ("q", "quit")]
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use egregore_domain::ports::DaemonPollingState;

    use super::{HINTS_WIDTH, action, hints};
    use crate::model::{Action, Model, Phase, Prompt, Screen, Scroll};
    use crate::queue::Kind;

    fn hints_width(model: &Model) -> usize {
        let pairs = hints(model);
        let spaces = 3 * pairs.len() - 2;
        pairs.iter().map(|(key, what)| key.chars().count() + what.chars().count()).sum::<usize>() + spaces
    }

    #[test]
    fn the_paused_hints_are_the_widest_and_fill_the_room_kept_for_them() {
        // Setup
        let mut states = Vec::new();
        for polling in [DaemonPollingState::Paused, DaemonPollingState::Polling] {
            for open in [None, Some(Kind::Decision), Some(Kind::Approval), Some(Kind::SpecReview)] {
                let mut model = Model::new();
                model.phase = Phase::Running;
                model.polling = polling;
                model.open = open;
                states.push(model);
            }
        }
        let mut config = Model::new();
        config.phase = Phase::Running;
        config.screen = Screen::Config;
        states.push(config);
        states.push(Model::new());

        // Execute
        let widths: Vec<usize> = states.iter().map(hints_width).collect();

        // Assert
        assert_eq!(widths.iter().max(), Some(&usize::from(HINTS_WIDTH)));
        assert_eq!(widths[0], usize::from(HINTS_WIDTH));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn the_same_key_means_different_things_with_and_without_an_open_approval() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let closed = action(&model, key(KeyCode::Char('a')));
        model.open = Some(Kind::Approval);
        let open = (action(&model, key(KeyCode::Char('y'))), action(&model, key(KeyCode::Char('n'))));

        // Assert
        assert_eq!(closed, Some(Action::Open(Kind::Approval)));
        assert_eq!(open, (Some(Action::Approve), Some(Action::Refuse)));
    }

    #[test]
    fn while_writing_every_letter_is_text_even_the_ones_that_are_keys() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        model.open = Some(Kind::Decision);
        model.prompt = Prompt::Writing(String::new());

        // Execute
        let typed = action(&model, key(KeyCode::Char('q')));

        // Assert
        assert_eq!(typed, Some(Action::Type('q')));
    }

    #[test]
    fn c_opens_the_config_view_where_the_arrows_scroll_and_c_goes_back() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let opened = action(&model, key(KeyCode::Char('c')));
        model.screen = Screen::Config;
        let inside = (action(&model, key(KeyCode::Down)), action(&model, key(KeyCode::Char('c'))));

        // Assert
        assert_eq!(opened, Some(Action::ShowConfig));
        assert_eq!(inside, (Some(Action::Scroll(Scroll::Down)), Some(Action::HideConfig)));
    }

    #[test]
    fn g_and_l_do_nothing_on_the_main_screen() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let keys = (action(&model, key(KeyCode::Char('g'))), action(&model, key(KeyCode::Char('l'))));

        // Assert
        assert_eq!(keys, (None, None));
    }

    #[test]
    fn asked_to_quit_q_or_a_second_ctrl_c_quits_and_any_other_key_stays() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);

        // Execute
        let first = action(&model, ctrl_c);
        model.prompt = Prompt::ConfirmStop;
        let answers = [key(KeyCode::Char('q')), ctrl_c, key(KeyCode::Char('y'))].map(|pressed| action(&model, pressed));

        // Assert
        assert_eq!(first, Some(Action::AskStop));
        assert_eq!(answers, [Some(Action::Stop), Some(Action::Stop), Some(Action::Cancel)]);
    }

    #[test]
    fn the_arrows_scroll_the_log_on_the_main_screen() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let keys = (action(&model, key(KeyCode::Up)), action(&model, key(KeyCode::Char('j'))));

        // Assert
        assert_eq!(keys, (Some(Action::Scroll(Scroll::Up)), Some(Action::Scroll(Scroll::Down))));
    }

    #[test]
    fn during_startup_only_stopping_is_available() {
        // Setup
        let model = Model::new();

        // Execute
        let keys = (action(&model, key(KeyCode::Char('p'))), action(&model, key(KeyCode::Char('q'))));

        // Assert
        assert_eq!(keys, (None, Some(Action::AskStop)));
    }
}
