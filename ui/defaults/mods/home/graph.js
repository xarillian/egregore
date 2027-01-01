// Draws what blocks the queue: a box for each issue, with an arrow from each blocker to what it blocks.
import { PathBuilder, div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { pathOf, titleLines } from "./blockers.js";
import { pressable } from "./item.js";
import { lastPart } from "./keys.js";
import { iconButton } from "./menus.js";

const BOX = { width: 240, height: 76 };
const COLUMN = 300;
const ROW = 96;
const PADDING = 30;
const LINE = 19;
const FADED = 0.22;
const LOOSE = { width: 220, gap: 10 };

const cornerOf = ({ column, row }) => ({ x: column * COLUMN, y: row * ROW });

const canvas = (path, color, width, height) =>
  globalThis.window.paint_path(path, color).absolute().top(0).left(0).w(width).h(height);

function arrow(from, to, width) {
  const [a, b] = [cornerOf(from), cornerOf(to)];
  const [startY, endY, end] = [a.y + BOX.height / 2, b.y + BOX.height / 2, b.x - 2];
  return PathBuilder.stroke(width)
    .move_to(a.x + BOX.width, startY).line_to(end - 28, startY).line_to(end - 28, endY).line_to(end, endY)
    .move_to(end - 7, endY - 5).line_to(end, endY).line_to(end - 7, endY + 5).build();
}

function outline(stroke) {
  const [right, bottom] = [BOX.width - 1, BOX.height - 1];
  return stroke.move_to(1, 1).line_to(right, 1).line_to(right, bottom).line_to(1, bottom).close().build();
}

const FRAMES = {
  queued: (t, isLit) => [outline(PathBuilder.stroke(isLit ? 2.5 : 1.5)), t.solid],
  other: (t, isLit) => [outline(PathBuilder.stroke(isLit ? 2.5 : 1.5).dash_array([5, 4])), t.muted],
};
const NOTES = { queued: "", finished: ", done", other: ", not in the queue" };

function box(t, shown, page, { isLit, isFaded }) {
  const { id, key, project, title, state } = shown;
  const { x, y } = cornerOf(shown);
  const frame = FRAMES[state]?.(t, isLit);
  const name = project ? page.keyOf({ project, issue: key }) : lastPart(key);
  return div().id(`graph-box-${id}`).absolute().left(x).top(y).w(BOX.width).h(BOX.height)
    .when(isFaded, (el) => el.opacity(FADED))
    .on_hover((isOver, cx) => page.trace(id, isOver, cx))
    .when(Boolean(frame), (el) => el.child(canvas(...frame, BOX.width, BOX.height)))
    .child(pressable(t, `graph-${id}`, "enabled", (cx) => page.follow(shown, cx)).absolute().left(1).top(1)
      .w(BOX.width - 2).h(BOX.height - 2).px(9).pt(5).overflow_hidden().whitespace_nowrap()
      .when(state === "finished", (el) => el.bg(t.raised))
      .when(state === "other", (el) => el.text_color(t.muted))
      .child(v_flex().size_full().items_start()
        .child(div().text_size(13).line_height(LINE / 13).text_color(t.muted).child(`${name}${NOTES[state]}`))
        .children(titleLines(title).map((line) => div().text_size(14).line_height(LINE / 14).child(line)))));
}

function drawing(t, { boxes, edges }, page) {
  const places = new Map(boxes.map((box) => [box.id, box]));
  const width = Math.max(...boxes.map(({ column }) => column)) * COLUMN + BOX.width + 2;
  const height = Math.max(...boxes.map(({ row }) => row)) * ROW + BOX.height + 2;
  const traced = places.has(page.traced) ? pathOf(edges, page.traced) : null;
  const line = (edge) => {
    const isLit = traced?.edges.has(edge) ?? false;
    return div().absolute().top(0).left(0).w(width).h(height).when(Boolean(traced) && !isLit, (el) => el.opacity(FADED))
      .child(canvas(arrow(places.get(edge.from), places.get(edge.to), isLit ? 3 : 1.5), isLit ? t.red : t.solid, width, height));
  };
  return div().id("graph-scroll").w_full().flex_none().pb(20).overflow_x_scroll()
    .child(div().id("graph-drawing").relative().flex_none().w(width).h(height)
      .children(edges.map(line))
      .children(boxes.map((shown) => box(t, shown, page, {
        isLit: traced?.boxes.has(shown.id) ?? false,
        isFaded: Boolean(traced) && !traced.boxes.has(shown.id),
      }))));
}

function looseIssues(t, issues, page) {
  const room = Math.max(0, page.width - 2 * PADDING);
  const across = Math.max(1, Math.floor((room + LOOSE.gap) / (LOOSE.width + LOOSE.gap)));
  const width = Math.floor((room - (across - 1) * LOOSE.gap) / across);
  return [
    div().mt(18).text_size(18).font_semibold().child("No dependencies"),
    h_flex().w_full().mt(10).flex_wrap().items_stretch().gap(LOOSE.gap).children(issues.map((issue) =>
      pressable(t, `graph-loose-${issue.id}`, "enabled", (cx) => page.showRow(issue, cx)).w(width).px(10).py(8)
        .bg(t.raised).hover((s) => s.bg(t.hover))
        .child(v_flex().w_full().items_start()
          .child(div().text_size(13).text_color(t.muted).child(page.keyOf(issue)))
          .child(div().w_full().child(issue.title ?? ""))))),
  ];
}

const unreadText = ({ name, error }) =>
  (error ? `The graph of ${name} cannot be read: ${error}` : `The graph of ${name} is not read yet.`);

// `graph` is what `queueGraph` returns, and `unread` has the projects whose graph has not been read.
export function graphPage(t, { graph, unread }, page) {
  const { boxes, loose } = graph;
  const quiet = (text) => div().text_color(t.muted).child(text);
  return v_flex().id("home-graph").size_full().overflow_y_scrollbar().mode("hover")
    .child(v_flex().w_full().px(PADDING).py(26)
      .child(h_flex().mb(18).child(iconButton(t, "graph-back", { icon: "back", label: "Back", fill: t.background }, (cx) => page.showQueue(cx)).p(3)))
      .children(unread.map((project) => quiet(unreadText(project))))
      .when(boxes.length > 0, (el) => el.child(drawing(t, graph, page)))
      .when(!boxes.length && !unread.length, (el) => el.child(quiet("Nothing in the queue blocks anything else.")))
      .when(loose.length > 0, (el) => el.children(looseIssues(t, loose, page))));
}
