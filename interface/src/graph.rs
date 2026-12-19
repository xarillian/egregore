//! Interactive ANSI box-drawing Ratatui renderer for `Panel::Graph`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use egregore_contracts::graph::{
    EdgeCourse, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
use egregore_style::palette::{BAUHAUS_BLUE, BAUHAUS_RED, CONCRETE, Mode, WORKSHOP_GOLD};

/// Width of one rendered issue box in terminal cells.
const BOX_W: usize = 24;
/// Height of one rendered issue box in terminal cells.
const BOX_H: usize = 4;
/// Horizontal gap between stage columns (holds orthogonal edge routing).
const COL_GAP: usize = 5;
/// Vertical gap between stacked boxes in the same column.
const ROW_GAP: usize = 1;
/// Top row reserved for stage numerals.
const STAGE_BAND: usize = 2;

/// Direction for moving focus or panning inside `Panel::Graph`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GraphDir {
    Left,
    Right,
    Up,
    Down,
}

/// Drawable state passed to [`render_graph`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct GraphViewState<'a> {
    pub(crate) graphs: &'a [GraphSnapshot],
    pub(crate) project_idx: usize,
    pub(crate) selected: usize,
    pub(crate) scroll_x: usize,
    pub(crate) scroll_y: usize,
    pub(crate) mode: Mode,
}

/// Renders the active project's dependency graph into `rect` with ANSI box-drawing characters and an inspector footer.
pub(crate) fn render_graph(rect: Rect, state: GraphViewState<'_>, buf: &mut Buffer) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let ink = Style::new().fg(state.mode.ink().color());
    let bold = ink.add_modifier(Modifier::BOLD);
    let quiet = Style::new().fg(CONCRETE.color());
    let Some(snapshot) = state.graphs.get(state.project_idx) else {
        buf.set_stringn(rect.x, rect.y, "No dependency graph snapshots loaded yet.", usize::from(rect.width), quiet);
        return;
    };

    let header = format!("{}  ({}/{})", snapshot.project, state.project_idx + 1, state.graphs.len().max(1));
    buf.set_stringn(rect.x, rect.y, &header, usize::from(rect.width), bold);

    let footer_rows: u16 = if rect.height >= 8 { 2 } else { 0 };
    let canvas_y = rect.y.saturating_add(1);
    let canvas_h = rect.height.saturating_sub(1 + footer_rows);
    let canvas = Rect::new(rect.x, canvas_y, rect.width, canvas_h);

    if snapshot.nodes.is_empty() {
        buf.set_stringn(
            canvas.x,
            canvas.y + 1,
            "No blocking relations or open issues.",
            usize::from(canvas.width),
            quiet,
        );
        return;
    }

    let max_graph_col = snapshot.nodes.iter().filter(|n| n.placement == NodePlacement::Graph).map(|n| n.column).max();
    let max_graph_row = snapshot.nodes.iter().filter(|n| n.placement == NodePlacement::Graph).map(|n| n.row).max();

    let view = CanvasView { area: canvas, scroll_x: state.scroll_x, scroll_y: state.scroll_y };

    // Draw stage numerals along the top band.
    if let Some(cols) = max_graph_col {
        for col in 0..=cols {
            let x = col * (BOX_W + COL_GAP) + BOX_W / 2;
            put_cell_str(view, x, 0, &(col + 1).to_string(), quiet, buf);
        }
    }

    let shelf_y = max_graph_row.map_or(STAGE_BAND, |r| STAGE_BAND + (r + 1) * (BOX_H + ROW_GAP) + 1);
    let has_loose = snapshot.nodes.iter().any(|n| n.placement == NodePlacement::Loose);
    if has_loose {
        let rule = "─── loose ───";
        put_cell_str(view, 0, shelf_y.saturating_sub(1), rule, quiet, buf);
    }

    let origin = |node: &GraphNode| -> (usize, usize) {
        let base_y = if node.placement == NodePlacement::Loose { shelf_y } else { STAGE_BAND };
        (node.column * (BOX_W + COL_GAP), base_y + node.row * (BOX_H + ROW_GAP))
    };

    // Draw orthogonal edges beneath boxes.
    for edge in &snapshot.edges {
        let (Some(from), Some(to)) = (snapshot.nodes.get(edge.from_index), snapshot.nodes.get(edge.to_index)) else {
            continue;
        };
        if from.placement != NodePlacement::Graph || to.placement != NodePlacement::Graph {
            continue;
        }
        let (fx, fy) = origin(from);
        let (tx, ty) = origin(to);
        let style = if edge.course == EdgeCourse::Cycle { Style::new().fg(BAUHAUS_RED.color()) } else { quiet };
        draw_edge(view, (fx + BOX_W, fy + 1), (tx, ty + 1), style, buf);
    }

    // Draw issue boxes.
    for (idx, node) in snapshot.nodes.iter().enumerate() {
        let (x, y) = origin(node);
        let focus = if idx == state.selected { NodeFocus::Focused } else { NodeFocus::Plain };
        draw_node(view, x, y, node, focus, state, buf);
    }

    // Draw 2-line inspector footer for the focused node.
    if footer_rows == 2
        && let Some(node) = snapshot.nodes.get(state.selected)
    {
        let fy = rect.bottom().saturating_sub(2);
        let hold = hold_text(&node.hold);
        let bn =
            if node.holds_up.len() >= 3 { format!(" · bottleneck ({})", node.holds_up.len()) } else { String::new() };
        let line1 = format!("{}  {}  [{} · {hold}{bn}]", node.key, node.title, node.status);
        let line2 = node.url.as_deref().unwrap_or("");
        buf.set_stringn(rect.x, fy, &line1, usize::from(rect.width), bold);
        if !line2.is_empty() {
            buf.set_stringn(rect.x, fy + 1, line2, usize::from(rect.width), quiet);
        }
    }
}

#[derive(Clone, Copy)]
struct CanvasView {
    area: Rect,
    scroll_x: usize,
    scroll_y: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeFocus {
    Focused,
    Plain,
}

fn draw_edge(canvas: CanvasView, (x1, y1): (usize, usize), (x2, y2): (usize, usize), style: Style, buf: &mut Buffer) {
    if x2 <= x1 {
        let mid_y = y1.min(y2);
        put_cell_str(canvas, x1, mid_y, "↺", style, buf);
        return;
    }
    let mid_x = x1 + (x2 - x1) / 2;
    for x in x1..mid_x {
        put_cell_str(canvas, x, y1, "─", style, buf);
    }
    if y1 == y2 {
        put_cell_str(canvas, mid_x, y1, "─", style, buf);
    } else if y1 < y2 {
        put_cell_str(canvas, mid_x, y1, "┐", style, buf);
        for y in (y1 + 1)..y2 {
            put_cell_str(canvas, mid_x, y, "│", style, buf);
        }
        put_cell_str(canvas, mid_x, y2, "└", style, buf);
    } else {
        put_cell_str(canvas, mid_x, y1, "┘", style, buf);
        for y in (y2 + 1)..y1 {
            put_cell_str(canvas, mid_x, y, "│", style, buf);
        }
        put_cell_str(canvas, mid_x, y2, "┌", style, buf);
    }
    for x in (mid_x + 1)..x2.saturating_sub(1) {
        put_cell_str(canvas, x, y2, "─", style, buf);
    }
    put_cell_str(canvas, x2.saturating_sub(1), y2, "▶", style, buf);
}

fn draw_node(
    canvas: CanvasView,
    x: usize,
    y: usize,
    node: &GraphNode,
    focus: NodeFocus,
    state: GraphViewState<'_>,
    buf: &mut Buffer,
) {
    let mode = state.mode;
    let focused = focus == NodeFocus::Focused;
    let is_bottleneck = node.holds_up.len() >= 3;
    let is_cycle = matches!(node.hold, GraphHold::InCycle(_));
    let border_style = if focused {
        Style::new().fg(WORKSHOP_GOLD.color()).add_modifier(Modifier::BOLD)
    } else if is_cycle || is_bottleneck {
        Style::new().fg(BAUHAUS_RED.color())
    } else if node.progress == GraphProgress::Finished || node.membership == NodeMembership::Outside {
        Style::new().fg(CONCRETE.color())
    } else if node.progress == GraphProgress::Started {
        Style::new().fg(BAUHAUS_BLUE.color())
    } else {
        Style::new().fg(mode.ink().color())
    };
    let text_style = if focused {
        Style::new().fg(mode.ink().color()).add_modifier(Modifier::BOLD)
    } else if node.progress == GraphProgress::Finished {
        Style::new().fg(CONCRETE.color())
    } else {
        Style::new().fg(mode.ink().color())
    };

    let (tl, tr, bl, br, h, v) =
        if focused { ("╔", "╗", "╚", "╝", "═", "║") } else { ("┌", "┐", "└", "┘", "─", "│") };
    let inner_w = BOX_W.saturating_sub(2);
    let top = format!("{tl}{}{tr}", h.repeat(inner_w));
    let bot = format!("{bl}{}{br}", h.repeat(inner_w));
    let label_line = format!("{v}{:<width$}{v}", truncate(&node.label, inner_w), width = inner_w);
    let title_line = format!("{v}{:<width$}{v}", truncate(&node.title, inner_w), width = inner_w);

    put_cell_str(canvas, x, y, &top, border_style, buf);
    put_cell_str(canvas, x, y + 1, &label_line, text_style, buf);
    put_cell_str(canvas, x, y + 2, &title_line, text_style, buf);
    put_cell_str(canvas, x, y + 3, &bot, border_style, buf);
}

fn put_cell_str(canvas: CanvasView, gx: usize, gy: usize, text: &str, style: Style, buf: &mut Buffer) {
    if gy < canvas.scroll_y {
        return;
    }
    let rel_y = gy - canvas.scroll_y;
    if rel_y >= usize::from(canvas.area.height) {
        return;
    }
    let screen_y = canvas.area.y + u16::try_from(rel_y).unwrap_or(u16::MAX);
    let chars: Vec<char> = text.chars().collect();
    for (idx, ch) in chars.iter().enumerate() {
        let cx = gx + idx;
        if cx < canvas.scroll_x {
            continue;
        }
        let rel_x = cx - canvas.scroll_x;
        if rel_x >= usize::from(canvas.area.width) {
            break;
        }
        let screen_x = canvas.area.x + u16::try_from(rel_x).unwrap_or(u16::MAX);
        if let Some(cell) = buf.cell_mut((screen_x, screen_y)) {
            cell.set_char(*ch).set_style(style);
        }
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        let head: String = collected.chars().take(max_chars - 1).collect();
        format!("{head}…")
    } else {
        collected
    }
}

fn hold_text(hold: &GraphHold) -> String {
    match hold {
        GraphHold::Finished => "finished".to_owned(),
        GraphHold::Free => "unblocked".to_owned(),
        GraphHold::WaitsOn(keys) => format!("waits on {}", keys.join(", ")),
        GraphHold::HeldOutside(keys) => format!("held outside by {}", keys.join(", ")),
        GraphHold::InCycle(keys) => format!("cycle with {}", keys.join(", ")),
    }
}

/// Chooses the next focused node index in `dir`, or returns `None` when none lies in that direction.
pub(crate) fn move_focus(snapshot: &GraphSnapshot, current: usize, dir: GraphDir) -> Option<usize> {
    let cur = snapshot.nodes.get(current)?;
    let (cur_x, cur_y) = (cur.column, cur.row);
    snapshot
        .nodes
        .iter()
        .enumerate()
        .filter(|(idx, node)| {
            *idx != current
                && match dir {
                    GraphDir::Right => node.column > cur_x,
                    GraphDir::Left => node.column < cur_x,
                    GraphDir::Down => node.column == cur_x && node.row > cur_y,
                    GraphDir::Up => node.column == cur_x && node.row < cur_y,
                }
        })
        .min_by_key(|(_, node)| {
            let dx = node.column.abs_diff(cur_x);
            let dy = node.row.abs_diff(cur_y);
            match dir {
                GraphDir::Left | GraphDir::Right => (dx, dy),
                GraphDir::Up | GraphDir::Down => (dy, dx),
            }
        })
        .map(|(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use egregore_contracts::graph::{
        EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
    };
    use egregore_style::palette::Mode;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::{GraphDir, GraphViewState, move_focus, render_graph};

    fn sample_snapshot() -> GraphSnapshot {
        GraphSnapshot {
            project: "acme/app".to_owned(),
            nodes: vec![
                GraphNode {
                    key: "acme/app#1".to_owned(),
                    label: "app#1".to_owned(),
                    title: "Root task".to_owned(),
                    status: "Todo".to_owned(),
                    progress: GraphProgress::Started,
                    membership: NodeMembership::Inside,
                    column: 0,
                    row: 0,
                    placement: NodePlacement::Graph,
                    hold: GraphHold::Free,
                    holds_up: vec!["#2".into(), "#3".into(), "#4".into()],
                    url: Some("https://example.com/1".to_owned()),
                },
                GraphNode {
                    key: "acme/app#2".to_owned(),
                    label: "app#2".to_owned(),
                    title: "Child task".to_owned(),
                    status: "Todo".to_owned(),
                    progress: GraphProgress::NotStarted,
                    membership: NodeMembership::Inside,
                    column: 1,
                    row: 0,
                    placement: NodePlacement::Graph,
                    hold: GraphHold::WaitsOn(vec!["app#1".to_owned()]),
                    holds_up: vec![],
                    url: None,
                },
                GraphNode {
                    key: "acme/app#9".to_owned(),
                    label: "app#9".to_owned(),
                    title: "Loose task".to_owned(),
                    status: "Todo".to_owned(),
                    progress: GraphProgress::NotStarted,
                    membership: NodeMembership::Inside,
                    column: 0,
                    row: 0,
                    placement: NodePlacement::Loose,
                    hold: GraphHold::Free,
                    holds_up: vec![],
                    url: None,
                },
            ],
            edges: vec![GraphEdge { from_index: 0, to_index: 1, course: EdgeCourse::Forward }],
            finished_note: "note".to_owned(),
        }
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_empty_state_when_no_graphs_are_loaded() {
        // Setup
        let area = Rect::new(0, 0, 60, 12);
        let mut buf = Buffer::empty(area);

        // Execute
        render_graph(
            area,
            GraphViewState { graphs: &[], project_idx: 0, selected: 0, scroll_x: 0, scroll_y: 0, mode: Mode::Day },
            &mut buf,
        );

        // Assert
        assert!(buffer_text(&buf).contains("No dependency graph snapshots loaded yet."));
    }

    #[test]
    fn renders_boxes_arrow_loose_shelf_and_inspector_footer() {
        // Setup
        let snap = sample_snapshot();
        let area = Rect::new(0, 0, 70, 18);
        let mut buf = Buffer::empty(area);

        // Execute
        render_graph(
            area,
            GraphViewState {
                graphs: std::slice::from_ref(&snap),
                project_idx: 0,
                selected: 0,
                scroll_x: 0,
                scroll_y: 0,
                mode: Mode::Night,
            },
            &mut buf,
        );
        let text = buffer_text(&buf);

        // Assert
        assert!(text.contains("acme/app"), "{text}");
        assert!(text.contains("app#1"), "{text}");
        assert!(text.contains("app#2"), "{text}");
        assert!(text.contains('▶'), "expected forward arrow head:\n{text}");
        assert!(text.contains("loose"), "expected loose shelf:\n{text}");
        assert!(text.contains("bottleneck (3)"), "expected bottleneck in footer:\n{text}");
        assert!(text.contains("https://example.com/1"), "expected URL in footer:\n{text}");
    }

    #[test]
    fn move_focus_navigates_right_and_left_between_columns() {
        // Setup
        let snap = sample_snapshot();

        // Execute
        let right = move_focus(&snap, 0, GraphDir::Right);
        let left = move_focus(&snap, 1, GraphDir::Left);

        // Assert
        assert_eq!(right, Some(1));
        assert_eq!(left, Some(0));
    }
}
