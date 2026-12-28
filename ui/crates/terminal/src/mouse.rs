//! What the mouse sends to a program that tracks it. The rules are Ghostty's
//! (`src/input/mouse_encode.zig` at 291fd05).

use crate::keys::Mods;

/// The events a program wants. A later mode replaces the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseTracking {
    /// Mode 9: presses of the first three buttons.
    Presses,
    /// Mode 1000: presses and releases.
    Clicks,
    /// Mode 1002: also motion while a button is held.
    Drags,
    /// Mode 1003: also motion with no button held.
    Motion,
}

impl MouseTracking {
    pub(crate) fn of_private_mode(mode: u16) -> Option<Self> {
        Some(match mode {
            9 => Self::Presses,
            1000 => Self::Clicks,
            1002 => Self::Drags,
            1003 => Self::Motion,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseFormat {
    #[default]
    X10,
    Utf8,
    Sgr,
    Urxvt,
    SgrPixels,
}

impl MouseFormat {
    pub(crate) fn of_private_mode(mode: u16) -> Option<Self> {
        Some(match mode {
            1005 => Self::Utf8,
            1006 => Self::Sgr,
            1015 => Self::Urxvt,
            1016 => Self::SgrPixels,
            _ => return None,
        })
    }

    fn is_sgr(self) -> bool {
        matches!(self, Self::Sgr | Self::SgrPixels)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseModes {
    pub tracking: Option<MouseTracking>,
    pub format: MouseFormat,
}

impl MouseModes {
    pub(crate) fn set(&mut self, mode: u16) {
        if let Some(tracking) = MouseTracking::of_private_mode(mode) {
            self.tracking = Some(tracking);
        } else if let Some(format) = MouseFormat::of_private_mode(mode) {
            self.format = format;
        }
    }

    /// Turns tracking off for any tracking mode, also one that another replaced. Programs send all
    /// of them when they exit.
    pub(crate) fn unset(&mut self, mode: u16) {
        if MouseTracking::of_private_mode(mode).is_some() {
            self.tracking = None;
        } else if MouseFormat::of_private_mode(mode).is_some() {
            self.format = MouseFormat::default();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

impl MouseButton {
    fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
            Self::WheelUp => 64,
            Self::WheelDown => 65,
            Self::WheelLeft => 66,
            Self::WheelRight => 67,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MouseEvent {
    pub action: MouseAction,
    /// `None` for motion with no button held.
    pub button: Option<MouseButton>,
    pub mods: Mods,
    /// Pixels from the grid's top left corner. A drag can leave the grid.
    pub x: f32,
    pub y: f32,
    pub button_held: bool,
}

/// The grid as it is laid out. Cells are in pixels, and at most zoom levels not whole ones.
#[derive(Clone, Copy, Debug)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: f32,
    pub cell_height: f32,
}

/// The reports sent to one program.
#[derive(Default)]
pub struct MouseReports {
    /// The last one, as motion would have reported it.
    last_motion: Vec<u8>,
}

impl MouseReports {
    /// Encodes `event`. Returns nothing for one the program did not ask for, and for motion that
    /// would repeat the last report.
    pub fn encode(&mut self, event: MouseEvent, modes: MouseModes, size: GridSize) -> Vec<u8> {
        let report = encode(event, modes, size).unwrap_or_default();
        if report.is_empty() {
            return report;
        }
        let motion = match event.action {
            MouseAction::Motion if report == self.last_motion => return Vec::new(),
            MouseAction::Motion => report.clone(),
            // A focus click must not start a drag in the same cell.
            MouseAction::Press => {
                encode(MouseEvent { action: MouseAction::Motion, ..event }, modes, size).unwrap_or_default()
            }
            MouseAction::Release => {
                encode(MouseEvent { action: MouseAction::Motion, button: None, ..event }, modes, size)
                    .unwrap_or_default()
            }
        };
        self.last_motion = motion;
        report
    }
}

fn encode(event: MouseEvent, modes: MouseModes, size: GridSize) -> Option<Vec<u8>> {
    let tracking = modes.tracking?;
    let button = event.button;
    let wanted = match tracking {
        MouseTracking::Presses => {
            event.action == MouseAction::Press
                && matches!(button, Some(MouseButton::Left | MouseButton::Middle | MouseButton::Right))
        }
        MouseTracking::Clicks => event.action != MouseAction::Motion,
        MouseTracking::Drags => button.is_some(),
        MouseTracking::Motion => true,
    };
    let follows_outside = matches!(tracking, MouseTracking::Drags | MouseTracking::Motion) && event.button_held;
    if !wanted || event.action != MouseAction::Release && is_outside(event, size) && !follows_outside {
        return None;
    }

    let code = button_code(event, tracking, modes.format);
    let column = cell_index(event.x, size.cell_width, size.columns);
    let row = cell_index(event.y, size.cell_height, size.rows);
    let last = if event.action == MouseAction::Release { 'm' } else { 'M' };
    Some(match modes.format {
        MouseFormat::X10 => {
            let offset = |n: u16| u8::try_from(n + 33).ok();
            vec![0x1b, b'[', b'M', 32 + code, offset(column)?, offset(row)?]
        }
        MouseFormat::Utf8 => {
            let offset = |n: u16| char::from_u32(u32::from(n) + 33);
            format!("\x1b[M{}{}{}", char::from(32 + code), offset(column)?, offset(row)?).into_bytes()
        }
        MouseFormat::Sgr => format!("\x1b[<{code};{};{}{last}", column + 1, row + 1).into_bytes(),
        MouseFormat::Urxvt => format!("\x1b[{};{};{}M", 32 + code, column + 1, row + 1).into_bytes(),
        MouseFormat::SgrPixels => {
            let (x, y) = (whole_pixels(event.x, size.cell_width), whole_pixels(event.y, size.cell_height));
            format!("\x1b[<{code};{x};{y}{last}").into_bytes()
        }
    })
}

fn button_code(event: MouseEvent, tracking: MouseTracking, format: MouseFormat) -> u8 {
    // The older formats don't say which button was released.
    let names_button = event.action != MouseAction::Release || format.is_sgr();
    let mut code = event.button.filter(|_| names_button).map_or(3, MouseButton::code);
    if tracking != MouseTracking::Presses {
        for (held, bit) in [(Mods::SHIFT, 4), (Mods::ALT, 8), (Mods::CTRL, 16)] {
            code += if event.mods.contains(held) { bit } else { 0 };
        }
    }
    code + if event.action == MouseAction::Motion { 32 } else { 0 }
}

fn is_outside(event: MouseEvent, size: GridSize) -> bool {
    let (width, height) = (f32::from(size.columns) * size.cell_width, f32::from(size.rows) * size.cell_height);
    !(0.0..=width).contains(&event.x) || !(0.0..=height).contains(&event.y)
}

fn cell_index(position: f32, cell: f32, cells: u16) -> u16 {
    ((position / cell.max(1.0)).max(0.0) as u16).min(cells.saturating_sub(1))
}

/// `position` in a grid whose cells are whole pixels, which is what a program computes with.
fn whole_pixels(position: f32, cell: f32) -> i32 {
    (position / cell.max(1.0) * cell.round().max(1.0)).round() as i32
}
