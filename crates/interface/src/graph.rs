//! Interactive ANSI box-drawing Ratatui renderer for `Panel::Graph`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use egregore_contracts::graph::{
    EdgeCourse, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
use egregore_style::palette::{BAUHAUS_BLUE, Mode, WORKSHOP_GOLD};
use egregore_style::text::TextStyles;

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
/// Cells from one stage column's left edge to the next.
const COL_STRIDE: usize = BOX_W + COL_GAP;
/// Cells from one stacked box's top edge to the next.
const ROW_STRIDE: usize = BOX_H + ROW_GAP;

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
    let styles = TextStyles::of(state.mode);
    let TextStyles { bold, quiet, .. } = styles;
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

    let view = CanvasView { area: canvas, scroll_x: state.scroll_x, scroll_y: state.scroll_y };

    // Draw stage numerals along the top band.
    if let Some(cols) = max_graph_col {
        for col in 0..=cols {
            let x = col * COL_STRIDE + BOX_W / 2;
            put_cell_str(view, x, 0, &(col + 1).to_string(), quiet, buf);
        }
    }

    let shelf_y = shelf_top(snapshot);
    let has_loose = snapshot.nodes.iter().any(|n| n.placement == NodePlacement::Loose);
    if has_loose {
        let rule = "─── loose ───";
        put_cell_str(view, 0, shelf_y.saturating_sub(1), rule, quiet, buf);
    }

    // Draw orthogonal edges beneath boxes.
    for edge in &snapshot.edges {
        let (Some(from), Some(to)) = (snapshot.nodes.get(edge.from_index), snapshot.nodes.get(edge.to_index)) else {
            continue;
        };
        if from.placement != NodePlacement::Graph || to.placement != NodePlacement::Graph {
            continue;
        }
        let (fx, fy) = origin(from, shelf_y);
        let (tx, ty) = origin(to, shelf_y);
        let style = if edge.course == EdgeCourse::Cycle { styles.red } else { quiet };
        draw_edge(view, (fx + BOX_W, fy + 1), (tx, ty + 1), style, buf);
    }

    // Draw issue boxes.
    for (idx, node) in snapshot.nodes.iter().enumerate() {
        let (x, y) = origin(node, shelf_y);
        let focus = if idx == state.selected { NodeFocus::Focused } else { NodeFocus::Plain };
        draw_node(view, x, y, node, focus, styles, buf);
    }

    // Draw 2-line inspector footer for the focused node.
    if footer_rows == 2
        && let Some(node) = snapshot.nodes.get(state.selected)
    {
        let fy = rect.bottom().saturating_sub(2);
        let hold = hold_text(&node.hold);
        let bn = if node.is_bottleneck() { format!(" · bottleneck ({})", node.holds_up.len()) } else { String::new() };
        let line1 = format!("{}  {}  [{} · {hold}{bn}]", node.key, node.title, node.status);
        buf.set_stringn(rect.x, fy, &line1, usize::from(rect.width), bold);
        if let Some(url) = &node.url {
            buf.set_stringn(rect.x, fy + 1, url, usize::from(rect.width), quiet);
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
    styles: TextStyles,
    buf: &mut Buffer,
) {
    let focused = focus == NodeFocus::Focused;
    let is_cycle = matches!(node.hold, GraphHold::InCycle(_));
    let border_style = if focused {
        Style::new().fg(WORKSHOP_GOLD.color()).add_modifier(Modifier::BOLD)
    } else if is_cycle || node.is_bottleneck() {
        styles.red
    } else if node.progress == GraphProgress::Finished || node.membership == NodeMembership::Outside {
        styles.quiet
    } else if node.progress == GraphProgress::Started {
        Style::new().fg(BAUHAUS_BLUE.color())
    } else {
        styles.ink
    };
    let text_style = if focused {
        styles.bold
    } else if node.progress == GraphProgress::Finished {
        styles.quiet
    } else {
        styles.ink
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
    for (idx, ch) in text.chars().enumerate() {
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
            cell.set_char(ch).set_style(style);
        }
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() > max_chars && max_chars > 1 {
        let head: String = text.chars().take(max_chars - 1).collect();
        format!("{head}…")
    } else {
        text.chars().take(max_chars).collect()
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

/// Returns the canvas row where the shelf of loose issues starts, below every row of the graph.
fn shelf_top(snapshot: &GraphSnapshot) -> usize {
    let rows = snapshot.nodes.iter().filter(|node| node.placement == NodePlacement::Graph).map(|node| node.row);
    rows.max().map_or(STAGE_BAND, |last| STAGE_BAND + (last + 1) * ROW_STRIDE + 1)
}

/// Returns the canvas column and row of the top left corner of `node`'s box.
fn origin(node: &GraphNode, shelf_top: usize) -> (usize, usize) {
    let top = if node.placement == NodePlacement::Loose { shelf_top } else { STAGE_BAND };
    (node.column * COL_STRIDE, top + node.row * ROW_STRIDE)
}

/// Returns the canvas scroll offsets that bring `node` of `snapshot` into view, with a margin above and to its left.
pub(crate) fn scroll_to(snapshot: &GraphSnapshot, node: &GraphNode) -> (usize, usize) {
    let (x, y) = origin(node, shelf_top(snapshot));
    (x.saturating_sub(12), y.saturating_sub(STAGE_BAND + 4))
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

    use super::{COL_STRIDE, GraphDir, GraphViewState, ROW_STRIDE, move_focus, render_graph, scroll_to};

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

    /// Returns the cell where `needle` starts in `buf`.
    fn position_of(buf: &Buffer, needle: &str) -> Option<(usize, usize)> {
        buffer_text(buf).lines().enumerate().find_map(|(y, line)| {
            let (before, _) = line.split_once(needle)?;
            Some((before.chars().count(), y))
        })
    }

    #[test]
    fn a_blocked_issue_is_drawn_one_column_right_and_a_loose_one_below_the_last_graph_row() {
        // Setup
        let mut snap = sample_snapshot();
        snap.nodes[1].row = 2;
        let area = Rect::new(0, 0, 90, 60);
        let mut buf = Buffer::empty(area);

        // Execute
        let graphs = std::slice::from_ref(&snap);
        let state = GraphViewState { graphs, project_idx: 0, selected: 0, scroll_x: 0, scroll_y: 0, mode: Mode::Night };
        render_graph(area, state, &mut buf);

        // Assert
        let (root_x, root_y) = position_of(&buf, "app#1 ").expect("root");
        let blocked = position_of(&buf, "app#2 ").expect("blocked issue");
        let loose = position_of(&buf, "app#9 ").expect("loose issue");
        assert_eq!(blocked, (root_x + COL_STRIDE, root_y + 2 * ROW_STRIDE));
        assert_eq!(loose, (root_x, root_y + 3 * ROW_STRIDE + 1));
    }

    #[test]
    fn scrolling_to_a_loose_issue_below_a_tall_graph_draws_its_box() {
        // Setup
        let mut snap = sample_snapshot();
        snap.nodes[1].row = 9;
        let area = Rect::new(0, 0, 70, 18);
        let mut buf = Buffer::empty(area);
        let (scroll_x, scroll_y) = scroll_to(&snap, &snap.nodes[2]);

        // Execute
        let graphs = std::slice::from_ref(&snap);
        let state = GraphViewState { graphs, project_idx: 0, selected: 2, scroll_x, scroll_y, mode: Mode::Night };
        render_graph(area, state, &mut buf);

        // Assert
        let text = buffer_text(&buf);
        assert!(text.contains("║app#9"), "{text}");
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
