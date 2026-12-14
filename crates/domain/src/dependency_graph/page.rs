//! Draws a dependency graph as a self-contained HTML page: a Bauhaus heading over an SVG of the graph, and a script
//! that traces the chain of the issue under the pointer.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::geometry::{BAR_HEIGHT, BOX_HEIGHT, BOX_WIDTH, Grid, Point};
use super::palette::{BLACK, BLUE, CONCRETE, GOLD, RED, STUDIO_WHITE, YELLOW};
use super::{Arrow, Course, DependencyGraph, FINISHED_NOTE, Hold, IssueBox};
use crate::ports::{Membership, Progress};

const TITLE_CHARS: usize = 32;
const MARK_CHARS: usize = 34;
const STYLE: &str = include_str!("page.css");
/// Jost, the geometric sans the page is set in, embedded so the page looks the same on a machine without it. It is
/// the Latin subset Google Fonts serves; any other character falls back through the font stack.
const JOST: &[u8] = include_bytes!("../../../../assets/fonts/jost-latin.woff2");
const JOST_RANGE: &str = "U+0000-00FF, U+0131, U+0152-0153, U+02BB-02BC, U+02C6, U+02DA, U+02DC, U+0304, U+0308, \
                          U+0329, U+2000-206F, U+20AC, U+2122, U+2191, U+2193, U+2212, U+2215, U+FEFF, U+FFFD";
const SCRIPT: &str = include_str!("page.js");
const ZOOM: &str = "<div class=\"group\" role=\"group\" aria-label=\"Zoom\">\
                    <button type=\"button\" data-zoom=\"out\" aria-label=\"Zoom out\">\u{2212}</button>\
                    <button type=\"button\" data-zoom=\"fit\" aria-label=\"Fit the graph to the window\">\u{2922}</button>\
                    <button type=\"button\" data-zoom=\"in\" aria-label=\"Zoom in\">+</button></div>";
const BOTTLENECKS: &str =
    "<button type=\"button\" class=\"toggle\" data-bottlenecks aria-pressed=\"false\">bottlenecks</button>";

/// Renders `graph` of `project` as a self-contained HTML page.
#[must_use]
pub fn render_html(graph: &DependencyGraph, project: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n\
         <style>\n{font}{palette}{STYLE}</style>\n</head>\n<body>\n{heading}<main>\n{svg}</main>\n{controls}\
         <script>\n{SCRIPT}</script>\n</body>\n</html>\n",
        title = escape(&format!("{project} dependency graph")),
        font = font_css(),
        palette = palette_css(),
        heading = heading(graph, project),
        svg = graph_svg(graph, project),
        controls = controls(graph),
    )
}

/// Draws the buttons in the corner: the bottlenecks toggle when any issue is one, then the zoom.
fn controls(graph: &DependencyGraph) -> String {
    let bottlenecks = if graph.boxes().iter().any(IssueBox::is_bottleneck) { BOTTLENECKS } else { "" };
    format!("<nav class=\"controls\">{bottlenecks}{ZOOM}</nav>\n")
}

fn font_css() -> String {
    format!(
        "@font-face {{\n  font-family: Jost;\n  font-weight: 400 700;\n  font-display: block;\n  \
         src: url(data:font/woff2;base64,{}) format(\"woff2\");\n  unicode-range: {JOST_RANGE};\n}}\n",
        STANDARD.encode(JOST)
    )
}

/// Returns the palette as CSS variables: studio white ground and black ink by day, and the two swapped by night.
fn palette_css() -> String {
    format!(
        ":root {{\n  color-scheme: light dark;\n  --ground: light-dark({STUDIO_WHITE}, {BLACK});\n  \
         --ink: light-dark({BLACK}, {STUDIO_WHITE});\n  --red: {RED};\n  --yellow: {YELLOW};\n  --blue: {BLUE};\n  \
         --concrete: {CONCRETE};\n  --gold: {GOLD};\n  --black: {BLACK};\n  --white: {STUDIO_WHITE};\n}}\n"
    )
}

/// Draws the project name over a heavy rule, then the legend.
fn heading(graph: &DependencyGraph, project: &str) -> String {
    let mut out = format!(
        "<header>\n<h1>{} <span class=\"subject\">dependency graph</span></h1>\n<div class=\"rule\"></div>\n<ul class=\"legend\">\n",
        escape(project)
    );
    for progress in [Progress::NotStarted, Progress::Started, Progress::Finished] {
        let note = if progress == Progress::Finished {
            format!(" title=\"{}\"", escape(FINISHED_NOTE))
        } else {
            String::new()
        };
        out.push_str(&format!(
            "<li{note}><svg viewBox=\"-1 -1 16 16\">{}</svg>{}</li>\n",
            glyph(progress, (0, 1)),
            progress_name(progress)
        ));
    }
    out.push_str(
        "<li><svg viewBox=\"0 0 16 16\"><rect class=\"outside-swatch\" x=\"1.5\" y=\"1.5\" width=\"13\" \
         height=\"13\"/></svg>Outside the project</li>\n",
    );
    if !graph.cycles().is_empty() {
        out.push_str("<li><svg viewBox=\"0 0 24 16\"><path class=\"cycle-swatch\" d=\"M0,8 H24\"/></svg>Cycle</li>\n");
    }
    out.push_str("</ul>\n</header>\n");
    out
}

fn graph_svg(graph: &DependencyGraph, project: &str) -> String {
    let grid = Grid::of(graph);
    let (width, height) = (grid.width + 4, grid.height + 4);
    let mut svg = format!(
        "<svg class=\"graph\" xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
         viewBox=\"-2 -2 {width} {height}\">\n<defs><marker id=\"head\" viewBox=\"0 0 10 10\" refX=\"10\" refY=\"5\" \
         markerWidth=\"5\" markerHeight=\"5\" orient=\"auto\"><path d=\"M0,0 L10,5 L0,10 Z\" fill=\"context-stroke\"/>\
         </marker></defs>\n"
    );
    for column in 0..grid.columns() {
        svg.push_str(&stage(column, grid.column_x(column)));
    }
    for (arrow, points) in graph.arrows().iter().zip(grid.routes(graph)) {
        svg.push_str(&arrow_path(graph, arrow, &points));
    }
    for issue in graph.boxes() {
        svg.push_str(&issue_box(issue, grid.box_origin(issue), project));
    }
    if let Some(y) = grid.shelf_rule() {
        svg.push_str(&format!("<line class=\"shelf-rule\" x1=\"0\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\"/>\n", grid.width));
    }
    for issue in graph.loose() {
        svg.push_str(&issue_box(issue, grid.shelf_origin(issue), project));
    }
    svg.push_str("</svg>\n");
    svg
}

/// Draws the numeral over `column`, whose left edge is at `x`, with a rule running from it to the column's right edge.
fn stage(column: usize, x: usize) -> String {
    let numeral = (column + 1).to_string();
    let rule_from = x + 22 * numeral.len() + 10;
    format!(
        "<text class=\"stage\" x=\"{x}\" y=\"36\">{numeral}</text><line class=\"stage-rule\" x1=\"{rule_from}\" \
         y1=\"24\" x2=\"{}\" y2=\"24\"/>\n",
        x + BOX_WIDTH
    )
}

fn arrow_path(graph: &DependencyGraph, arrow: &Arrow, points: &[Point]) -> String {
    let path: Vec<String> = points.iter().map(|(x, y)| format!("{x},{y}")).collect();
    let class = match arrow.course {
        Course::Forward => "arrow",
        Course::Cycle => "arrow cycle",
    };
    let path = path.join(" L");
    // The casing, a wider line in the ground colour under each arrow, cuts a gap wherever a later arrow crosses an
    // earlier one, so the eye can tell a crossing from a junction.
    format!(
        "<g class=\"{class}\" data-from=\"{}\" data-to=\"{}\"><path class=\"casing\" d=\"M{path}\"/>\
         <path class=\"line\" d=\"M{path}\"/></g>\n",
        escape(&graph.boxes()[arrow.from].issue.key),
        escape(&graph.boxes()[arrow.to].issue.key),
    )
}

fn issue_box(issue: &IssueBox, (x, y): Point, project: &str) -> String {
    let related = &issue.issue;
    let mut classes = format!("issue {}", progress_class(related.progress));
    if related.membership == Membership::Outside {
        classes.push_str(" outside");
    }
    if issue.is_bottleneck() {
        classes.push_str(" bottleneck");
    }
    let status = match related.membership {
        Membership::Outside => format!("outside · {}", related.status),
        Membership::Inside => related.status.clone(),
    };
    let mark_class =
        if matches!(issue.hold, Hold::HeldOutside(_) | Hold::InCycle(_)) { "mark trouble" } else { "mark" };
    let body = format!(
        "<title>{tooltip}</title>\n<rect class=\"frame\" x=\"{x}\" y=\"{y}\" width=\"{BOX_WIDTH}\" \
         height=\"{BOX_HEIGHT}\"/>\n<rect class=\"bar\" x=\"{x}\" y=\"{y}\" width=\"{BOX_WIDTH}\" height=\"{BAR_HEIGHT}\"/>\n\
         {key}{status}{blocks}{title}{mark}{glyph}\n",
        tooltip = escape(&format!("{} {}\n{status}", related.key, related.title)),
        key = text("key", (x + 10, y + 17), label(&related.key, project)),
        status = text("status", (x + BOX_WIDTH - 10, y + 17), &status),
        blocks = if issue.is_bottleneck() {
            text("blocks", (x + BOX_WIDTH - 10, y + 17), &format!("blocks {}", issue.holds_up.len()))
        } else {
            String::new()
        },
        title = text("title", (x + 10, y + 50), &shorten(&related.title.to_lowercase(), TITLE_CHARS)),
        mark = text(mark_class, (x + 10, y + 69), &shorten(&mark(&issue.hold, project), MARK_CHARS)),
        glyph = glyph(related.progress, (x + BOX_WIDTH - 24, y + BOX_HEIGHT - 22)),
    );
    let linked = match &related.url {
        Some(url) => format!("<a href=\"{}\" target=\"_blank\">\n{body}</a>", escape(url)),
        None => body,
    };
    let held_up = if issue.is_bottleneck() {
        format!(" data-holds-up=\"{}\"", escape(&issue.holds_up.join(" ")))
    } else {
        String::new()
    };
    format!("<g class=\"{classes}\" data-key=\"{}\"{held_up}>\n{linked}</g>\n", escape(&related.key))
}

const fn progress_class(progress: Progress) -> &'static str {
    match progress {
        Progress::NotStarted => "not-started",
        Progress::Started => "started",
        Progress::Finished => "finished",
    }
}

/// Draws the mark of `progress` in a 14 pixel square at `(x, y)`: an open square, a yellow triangle, a blue circle.
fn glyph(progress: Progress, (x, y): Point) -> String {
    match progress {
        Progress::NotStarted => {
            format!("<rect class=\"glyph not-started\" x=\"{}\" y=\"{y}\" width=\"12\" height=\"12\"/>", x + 1)
        }
        Progress::Started => format!(
            "<path class=\"glyph started\" d=\"M{x},{bottom} L{middle},{y} L{right},{bottom} Z\"/>",
            bottom = y + 12,
            middle = x + 7,
            right = x + 14,
        ),
        Progress::Finished => {
            format!("<circle class=\"glyph finished\" cx=\"{}\" cy=\"{}\" r=\"6.5\"/>", x + 7, y + 6)
        }
    }
}

const fn progress_name(progress: Progress) -> &'static str {
    match progress {
        Progress::NotStarted => "Not started",
        Progress::Started => "Started",
        Progress::Finished => "Finished",
    }
}

/// Returns the key a box shows: `key` without the owner it shares with `project`, so `acme/other#4` reads
/// `other#4` on a graph of `acme/app`.
pub(super) fn label<'a>(key: &'a str, project: &str) -> &'a str {
    match project.split_once('/') {
        Some((owner, _)) => key.strip_prefix(owner).and_then(|rest| rest.strip_prefix('/')).unwrap_or(key),
        None => key,
    }
}

/// Returns the line under an issue's title that says what holds it.
pub(super) fn mark(hold: &Hold, project: &str) -> String {
    let labels = |keys: &[String]| keys.iter().map(|key| label(key, project)).collect::<Vec<_>>().join(", ");
    match hold {
        Hold::Finished => String::new(),
        Hold::Free => "unblocked".to_owned(),
        Hold::WaitsOn(keys) => format!("waits on {}", labels(keys)),
        Hold::HeldOutside(keys) => format!("held by {} outside", labels(keys)),
        Hold::InCycle(keys) => format!("in a cycle with {}", labels(keys)),
    }
}

fn text(class: &str, (x, y): Point, content: &str) -> String {
    format!("<text class=\"{class}\" x=\"{x}\" y=\"{y}\">{}</text>\n", escape(content))
}

/// Cuts `text` to `limit` characters, ending it with an ellipsis when it was longer.
fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}
