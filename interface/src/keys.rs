//! Reads the maintainer's keys as actions, which depend on what the interface shows.

use egregore_contracts::DaemonPollingState;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::board::{BoardAttachmentKind, Panel};
use crate::graph::GraphDir;
use crate::model::{Action, Model, Phase, Prompt, Screen, Scroll};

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
    match (model.panel, model.open_thread.is_some(), key.code) {
        (_, _, KeyCode::Char('l')) => Some(Action::SwitchPanel(Panel::Log)),
        (_, _, KeyCode::Char('m')) => Some(Action::SwitchPanel(Panel::Board)),
        (_, _, KeyCode::Char('g')) => Some(Action::SwitchPanel(Panel::Graph)),
        (_, _, KeyCode::Char('p')) => Some(Action::Pause),
        (_, _, KeyCode::Char('r')) => Some(Action::Resume),
        (_, _, KeyCode::Char('c')) => Some(Action::ShowConfig),
        (_, _, KeyCode::Char('q')) => Some(Action::AskStop),
        (Panel::Graph, _, KeyCode::Left) => Some(Action::GraphMove(GraphDir::Left)),
        (Panel::Graph, _, KeyCode::Right) => Some(Action::GraphMove(GraphDir::Right)),
        (Panel::Graph, _, KeyCode::Up) => Some(Action::GraphMove(GraphDir::Up)),
        (Panel::Graph, _, KeyCode::Down) => Some(Action::GraphMove(GraphDir::Down)),
        (Panel::Graph, _, KeyCode::Tab) => Some(Action::GraphNextProject),
        (Panel::Graph, _, KeyCode::BackTab) => Some(Action::GraphPrevProject),
        (Panel::Graph, _, KeyCode::Char('0') | KeyCode::Home) => Some(Action::GraphResetView),
        (Panel::Board, false, KeyCode::Enter) => Some(Action::OpenSelectedThread),
        (Panel::Board, false, KeyCode::Char('d')) => Some(Action::DismissThread),
        (Panel::Board, false, KeyCode::Char('u')) => Some(Action::UpvoteThread),
        (Panel::Board, false, KeyCode::Char('s')) => Some(Action::SnoozeThread),
        (Panel::Board, true, KeyCode::Esc) => Some(Action::CloseThread),
        (Panel::Board, true, KeyCode::Char('t')) => Some(Action::WriteReply),
        (Panel::Board, true, KeyCode::Char('d')) => Some(Action::DismissThread),
        (Panel::Board, true, KeyCode::Char('u')) => Some(Action::UpvoteThread),
        (Panel::Board, true, KeyCode::Char('s')) => Some(Action::SnoozeThread),
        (Panel::Board, true, KeyCode::Char('y')) => Some(Action::Approve),
        (Panel::Board, true, KeyCode::Char('n')) => Some(Action::Refuse),
        (Panel::Board, true, KeyCode::Char('e')) => Some(Action::Revise),
        (Panel::Board, true, KeyCode::Char(digit @ '1'..='9')) => {
            digit.to_digit(10).and_then(|n| usize::try_from(n).ok()).map(Action::ChooseOption)
        }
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

/// Columns the widest line of key hints takes. Layouts keep this much room on one row, since hints never wrap.
pub(crate) const HINTS_WIDTH: u16 = 54;

/// Returns the key hints for the bottom line: each key and what it does.
pub(crate) fn hints(model: &Model) -> Vec<(&'static str, &'static str)> {
    if model.phase != Phase::Running {
        return vec![("q", "quit")];
    }
    if model.screen == Screen::Config {
        return vec![("↑ ↓ k j", "scroll"), ("c", "back")];
    }
    match (model.panel, &model.open_thread) {
        (Panel::Board, Some(thread)) => {
            let active = thread.attachments.iter().find(|a| a.verdict.is_none());
            match active.map(|a| &a.payload) {
                Some(BoardAttachmentKind::Poll { .. }) => {
                    vec![("1-9", "vote"), ("t", "reply"), ("d", "dismiss"), ("esc", "back")]
                }
                Some(BoardAttachmentKind::FileRequest { .. }) => {
                    vec![("y", "approve"), ("n", "refuse"), ("t", "reply"), ("esc", "back")]
                }
                Some(BoardAttachmentKind::SpecDraft { .. }) => {
                    vec![("y", "approve"), ("e", "revise"), ("t", "reply"), ("esc", "back")]
                }
                _ => vec![("t", "reply"), ("d", "dismiss"), ("u", "up"), ("esc", "back")],
            }
        }
        (Panel::Board, None) => {
            vec![("enter", "open"), ("d", "dismiss"), ("u", "up"), ("l", "log"), ("q", "quit")]
        }
        (Panel::Graph, _) => {
            vec![("←→↑↓", "focus"), ("j k", "node"), ("tab", "proj"), ("l", "log"), ("m", "board")]
        }
        (Panel::Log, _) => {
            let pause = if model.polling == DaemonPollingState::Polling { ("p", "pause") } else { ("r", "resume") };
            vec![pause, ("m", "board"), ("g", "graph"), ("c", "config"), ("q", "quit")]
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use egregore_contracts::DaemonPollingState;

    use super::{HINTS_WIDTH, action, hints};
    use crate::board::Panel;
    use crate::model::{Action, Model, Phase, Prompt, Screen, Scroll};

    fn hints_width(model: &Model) -> usize {
        let pairs = hints(model);
        let spaces = 3 * pairs.len() - 2;
        pairs.iter().map(|(key, what)| key.chars().count() + what.chars().count()).sum::<usize>() + spaces
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn hints_fit_within_hints_width_in_every_panel() {
        // Setup
        let mut states = Vec::new();
        for polling in [DaemonPollingState::Paused, DaemonPollingState::Polling] {
            for panel in [Panel::Log, Panel::Board, Panel::Graph] {
                let mut model = Model::new();
                model.phase = Phase::Running;
                model.polling = polling;
                model.panel = panel;
                states.push(model);
            }
        }
        let mut config = Model::new();
        config.phase = Phase::Running;
        config.screen = Screen::Config;
        states.push(config);
        states.push(Model::new());

        // Execute
        let max_width = states.iter().map(hints_width).max().unwrap_or(0);

        // Assert
        assert!(max_width <= usize::from(HINTS_WIDTH), "max={max_width} > {HINTS_WIDTH}");
    }

    #[test]
    fn l_and_m_switch_between_log_and_board_outside_prompts() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let to_board = action(&model, key(KeyCode::Char('m')));
        let to_log = action(&model, key(KeyCode::Char('l')));
        model.prompt = Prompt::Writing(String::new());
        let while_typing = action(&model, key(KeyCode::Char('m')));

        // Assert
        assert_eq!(to_board, Some(Action::SwitchPanel(Panel::Board)));
        assert_eq!(to_log, Some(Action::SwitchPanel(Panel::Log)));
        assert_eq!(while_typing, Some(Action::Type('m')));
    }

    #[test]
    fn d_dismisses_on_board_and_arrows_scroll() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        model.panel = Panel::Board;

        // Execute
        let dismiss = action(&model, key(KeyCode::Char('d')));
        let down = action(&model, key(KeyCode::Char('j')));

        // Assert
        assert_eq!(dismiss, Some(Action::DismissThread));
        assert_eq!(down, Some(Action::Scroll(Scroll::Down)));
    }

    #[test]
    fn g_opens_graph_and_navigation_keys_move_focus_and_projects() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        let to_graph = action(&model, key(KeyCode::Char('g')));
        model.panel = Panel::Graph;

        // Execute
        let right = action(&model, key(KeyCode::Right));
        let next_proj = action(&model, key(KeyCode::Tab));
        let reset = action(&model, key(KeyCode::Char('0')));

        // Assert
        assert_eq!(to_graph, Some(Action::SwitchPanel(Panel::Graph)));
        assert_eq!(right, Some(Action::GraphMove(crate::graph::GraphDir::Right)));
        assert_eq!(next_proj, Some(Action::GraphNextProject));
        assert_eq!(reset, Some(Action::GraphResetView));
    }
}
