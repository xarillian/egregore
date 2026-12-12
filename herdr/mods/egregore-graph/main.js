// Draws one project's dependency graph natively, laid out like its HTML page and coloured by the Herdr theme, from the
// JSON drawing egregore keeps current beside that page. Egregore opens the tab with the `drawing` prop, that file's
// path, and the tab reads the file again whenever its folder changes, so the graph follows the daemon's rebuilds.
// Pointing at an issue traces everything it waits on and everything that waits on it; clicking an issue opens it in the
// tracker.

import { View, div, PathBuilder } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { checking, props, readTextFile, settings, theme, watchFolder } from "herdr";

const FONT = "Jost";
const BAR = 22;
const HEAD_LENGTH = 10;
const HEAD_WIDTH = 5;
// Below this the cards shrink past telling one from another, so zooming further out shows nothing new.
const MIN_ZOOM = 0.3;
const MAX_ZOOM = 4;

export default class GraphPane extends View {
  init(_props, cx) {
    this.path = props()?.drawing;
    this.drawing = null;
    this.error = this.path ? null : "Open this tab with egregore graph --herdr.";
    this.hovered = null;
    this.zoom = 1;
    this.pan = { x: 0, y: 0 };
    this.drag = null;
    this.dragged = false;
    this.bottlenecks = false;
    if (checking() || !this.path) return;
    this.load(cx);
    this.watch(cx);
  }

  async close() {
    this.watching = false;
    this.pendingWatch?.cancel();
  }

  load(cx) {
    cx.spawn(async (cx) => {
      try {
        const text = await readTextFile(this.path);
        this.drawing = text ? JSON.parse(text) : null;
        this.error = text ? null : `No graph at ${this.path} yet. Run egregore graph in the project's checkout.`;
      } catch (err) {
        this.error = String(err?.message ?? err);
      }
      cx.notify();
    });
  }

  // Egregore writes the drawing beside the file and renames it into place, so any change in the folder that names
  // the drawing, staged copy included, is worth a reread.
  watch(cx) {
    this.watching = true;
    const folder = this.path.slice(0, this.path.lastIndexOf("/"));
    cx.spawn(async (cx) => {
      while (this.watching) {
        this.pendingWatch = watchFolder(folder);
        const paths = await this.pendingWatch;
        if (!paths.length) return;
        if (paths.some((path) => path.startsWith(this.path))) this.load(cx);
      }
    });
  }

  render(cx) {
    if (!this.drawing) {
      const t = theme();
      return div().id("egregore-graph").size_full().p(24).bg(t.background).text_color(t.muted)
        .child(this.error ?? "Loading…");
    }
    const c = colours();
    return div().id("egregore-graph").relative().size_full().overflow_hidden().bg(c.ground).text_color(c.ink)
      .font_family(FONT).when(Boolean(this.drag), (el) => el.cursor_grabbing()).when(!this.drag, (el) => el.cursor_grab())
      .on_scroll_wheel((event, cx) => this.wheel(event, cx))
      .on_pinch((event, cx) => this.zoomAt(this.zoom * (1 + event.delta), local(event), cx))
      .on_mouse_down("left", (event, cx) => {
        this.drag = { x: event.position.x, y: event.position.y, pan: { ...this.pan } };
        this.dragged = false;
        cx.notify();
      })
      .on_mouse_move((event, cx) => this.panBy(event, cx))
      .on_window_mouse_up("left", (_event, cx) => {
        this.drag = null;
        cx.notify();
      })
      .child(v_flex().absolute().left(-this.pan.x).top(-this.pan.y).px(40).py(32).gap(20)
        .child(this.heading(c))
        .child(this.grid(c)))
      .child(this.controls(c));
  }

  heading(c) {
    const legend = [["not-started", "Not started"], ["started", "Started"], ["finished", "Finished"]]
      .map(([progress, name]) => entry(glyph(progress, c, 1), name)
        .when(progress === "finished", (el) => el.id("legend-finished").tooltip(this.drawing.finished_note)))
      .concat([entry(div().size(14).border_2().border_dashed().border_color(c.trouble), "Outside the project")])
      .concat(this.drawing.cycles ? [entry(div().w(22).h(2).bg(c.trouble), "Cycle")] : []);
    return v_flex().flex_none().gap(14)
      .child(h_flex().gap(14).items_center()
        .child(div().text_size(38).font_weight(700).child(this.drawing.project))
        .child(div().text_size(38).font_weight(400).child("dependency graph")))
      .child(div().h(6).w(720).bg(c.ink))
      .child(h_flex().gap(22).items_center().flex_wrap().text_size(14).children(legend));
  }

  grid(c) {
    const d = this.drawing;
    const z = this.zoom;
    const lit = this.hovered
      ? chain(d.arrows, this.hovered)
      : this.bottlenecks ? bottlenecks(d) : null;
    return div().id("egregore-graph-grid").relative().flex_none().w(d.width * z).h(d.height * z)
      .children(d.stages.map((x, column) => stage(x * z, column + 1, (d.boxes[0]?.width ?? 0) * z, z, c)))
      .children(d.arrows.map((arrow) => this.arrow(arrow, lit, z, c)))
      .when(d.shelf_rule != null, (el) => el.child(div().absolute().left(0).top((d.shelf_rule - 3) * z).w(d.width * z)
        .h(Math.max(1, 6 * z)).bg(c.rule)))
      .children(d.boxes.map((box) => this.box(box, lit, z, c)));
  }

  // Ctrl and the wheel zoom about the pointer; the wheel alone pans.
  wheel(event, cx) {
    const scale = settings().zoom ?? 1;
    if (event.modifiers.control) {
      cx.stop_propagation();
      this.zoomAt(this.zoom * Math.exp(event.delta.y * 0.002), local(event), cx);
      return;
    }
    const [dx, dy] = event.modifiers.shift ? [event.delta.y, event.delta.x] : [event.delta.x, event.delta.y];
    this.panTo({ x: this.pan.x - dx / scale, y: this.pan.y - dy / scale }, cx);
  }

  panBy(event, cx) {
    if (!this.drag || event.pressed_button !== "left") return;
    const scale = settings().zoom ?? 1;
    const [dx, dy] = [(event.position.x - this.drag.x) / scale, (event.position.y - this.drag.y) / scale];
    if (Math.abs(dx) + Math.abs(dy) > 4) this.dragged = true;
    this.panTo({ x: this.drag.pan.x - dx, y: this.drag.pan.y - dy }, cx);
  }

  panTo(pan, cx) {
    const d = this.drawing;
    this.pan = {
      x: Math.min(Math.max(0, pan.x), d.width * this.zoom),
      y: Math.min(Math.max(0, pan.y), d.height * this.zoom),
    };
    cx.notify();
  }

  // Scales the graph to `next`, keeping the point at `anchor` (view pixels; the view's corner when absent) in place.
  zoomAt(next, anchor, cx) {
    const zoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next));
    const at = anchor ?? { x: 0, y: 0 };
    const ratio = zoom / this.zoom;
    this.zoom = zoom;
    this.panTo({ x: (this.pan.x + at.x) * ratio - at.x, y: (this.pan.y + at.y) * ratio - at.y }, cx);
  }

  controls(c) {
    const any = this.drawing.boxes.some((box) => box.holds_up.length >= this.drawing.bottleneck_fan_out);
    return h_flex().absolute().right(20).bottom(20).gap(12)
      .when(any, (el) => el.child(button(c, "bottlenecks", "bottlenecks", (cx) => {
        this.bottlenecks = !this.bottlenecks;
        cx.notify();
      }, this.bottlenecks)))
      .child(h_flex()
        .child(button(c, "zoom-out", "−", (cx) => this.zoomAt(this.zoom / 1.25, null, cx)))
        .child(button(c, "zoom-reset", `${Math.round(this.zoom * 100)}%`, (cx) => this.zoomAt(1, null, cx)))
        .child(button(c, "zoom-in", "+", (cx) => this.zoomAt(this.zoom * 1.25, null, cx))));
  }

  arrow(arrow, lit, z, c) {
    const on = !lit || lit.arrows.has(arrow);
    const base = arrow.cycle ? c.trouble : c.ink;
    const colour = !lit ? base : on ? c.traced : `${base.slice(0, 7)}18`;
    const points = arrow.points.map(([x, y]) => [x * z, y * z]);
    const [tipX, tipY] = points.pop();
    const [fromX, fromY] = points.at(-1);
    const [dx, dy] = direction(fromX, fromY, tipX, tipY);
    const length = HEAD_LENGTH * z;
    points.push([tipX - dx * length * 0.8, tipY - dy * length * 0.8]);
    const trace = (width) => {
      let line = PathBuilder.stroke(width).move_to(points[0][0], points[0][1]);
      for (const [x, y] of points.slice(1)) line = line.line_to(x, y);
      return line;
    };
    const width = Math.max(1, (lit && on ? 3 : 2) * z);
    const line = arrow.cycle ? trace(width).dash_array([7 * z, 4 * z]) : trace(width);
    // The casing, a wider line in the ground colour under each arrow, cuts a gap wherever a later arrow crosses an
    // earlier one, so the eye can tell a crossing from a junction.
    return div().absolute().top(0).left(0).size_full()
      .when(on, (el) => el.child(paint(trace(7 * z).build(), c.ground)))
      .child(paint(line.build(), colour))
      .child(paint(head(dx, dy, tipX, tipY, z), colour));
  }

  box(box, lit, z, c) {
    const dim = lit && !lit.issues.has(box.key);
    const top = !this.hovered && lit?.top?.has(box.key);
    const pointed = this.hovered === box.key || top;
    const frame = box.outside ? c.trouble : c.ink;
    const bar = box.outside ? c.trouble : barColour(box.progress, c);
    const onBar = readable(bar, c);
    const status = box.outside ? `outside · ${box.status}` : box.status;
    const trouble = box.hold === "outside" || box.hold === "cycle";
    const barHeight = this.drawing.bar_height * z;
    return div().id(`issue-${box.key}`).absolute().left(box.x * z).top(box.y * z).w(box.width * z).h(box.height * z)
      .overflow_hidden().bg(c.ground).border_2().border_color(pointed ? c.traced : frame)
      .when(box.outside, (el) => el.border_dashed())
      .opacity(dim ? 0.14 : box.progress === "finished" ? 0.5 : 1)
      .tooltip(`${box.key} ${box.title}\n${status}`)
      .on_hover((on, cx) => {
        if (on) this.hovered = box.key;
        else if (this.hovered === box.key) this.hovered = null;
        cx.notify();
      })
      .when(Boolean(box.url), (el) => el.cursor_pointer().on_click((_e, cx) => {
        if (!this.dragged) cx.open_url(box.url);
      }))
      .child(v_flex().size_full()
        .child(h_flex().flex_none().h(barHeight - 2).px(8 * z).gap(8 * z).justify_between().items_center().bg(bar).text_color(onBar)
          .child(div().text_size(14 * z).font_weight(700).whitespace_nowrap().child(box.label))
          .child(div().text_size(11.5 * z).truncate().when(top, (el) => el.font_weight(700))
            .child(top ? `blocks ${box.holds_up.length}` : status)))
        .child(v_flex().pl(8 * z).pr(30 * z).pt(6 * z).gap(2 * z)
          .child(div().text_size(14 * z).font_weight(500).truncate().child(box.title.toLowerCase()))
          .child(div().text_size(11.5 * z).truncate()
            .text_color(trouble ? c.trouble : c.ink)
            .when(!trouble, (el) => el.opacity(0.75))
            .child(box.mark))))
      .child(div().absolute().right(8 * z).bottom(8 * z).child(glyph(box.progress, c, z)));
  }
}

// Returns the colour of the bar a box's key sits on: ink before work starts, then the started or finished colour.
function barColour(progress, c) {
  return { "not-started": c.ink, started: c.started, finished: c.finished }[progress];
}

// Returns where `event` fell inside the view, in the pixels the view is drawn in.
function local(event) {
  const scale = settings().zoom ?? 1;
  return event.local_position ? { x: event.local_position.x / scale, y: event.local_position.y / scale } : null;
}

// Returns the graph's colours from the Herdr theme. Started, finished, and trouble take the colours Herdr gives a
// working, done, and blocked agent, so the graph reads the way the rest of the window does.
function colours() {
  const t = theme();
  return {
    ground: t.background,
    ink: t.foreground,
    started: t.working,
    finished: t.done,
    trouble: t.blocked,
    traced: t.accent,
    rule: t.border,
  };
}

// Returns ground or ink, whichever has more contrast against `colour`, for text on a coloured bar.
function readable(colour, c) {
  return contrast(colour, c.ground) >= contrast(colour, c.ink) ? c.ground : c.ink;
}

function contrast(a, b) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

// Returns the WCAG relative luminance of a `#rrggbb` or `#rrggbbaa` colour.
function luminance(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function stage(x, number, width, z, c) {
  const digits = String(number).length;
  return div().absolute().left(x).top(0).w(width).h(40 * z)
    .child(div().absolute().left(0).top(0).text_size(34 * z).font_weight(700).child(String(number)))
    .child(div().absolute().left((22 * digits + 10) * z).right(0).top(23 * z).h(Math.max(1, 2 * z)).bg(c.rule));
}

function entry(mark, name) {
  return h_flex().gap(8).items_center().child(mark).child(name);
}

// Draws the mark of `progress` at scale `z`: an open square, a triangle in the started colour, or a circle in the
// finished colour, each outlined in ink.
function glyph(progress, c, z) {
  if (progress === "finished") return div().size(13 * z).rounded(7 * z).bg(c.finished).border_1().border_color(c.ink);
  if (progress === "not-started") return div().size(12 * z).border_2().border_color(c.ink);
  const triangle = [[0.75, 12.25], [7, 0.75], [13.25, 12.25]].map(([x, y]) => [x * z, y * z]);
  return div().relative().w(14 * z).h(13 * z)
    .child(paint(PathBuilder.fill().add_polygon(triangle, true).build(), c.started))
    .child(paint(PathBuilder.stroke(1.5).add_polygon(triangle, true).build(), c.ink));
}

function paint(path, colour) {
  return globalThis.window.paint_path(path, colour).absolute().top(0).left(0).size_full();
}

function direction(fromX, fromY, x, y) {
  const length = Math.hypot(x - fromX, y - fromY) || 1;
  return [(x - fromX) / length, (y - fromY) / length];
}

// Returns a filled arrowhead at scale `z` whose tip sits at (x, y), pointing along (dx, dy).
function head(dx, dy, x, y, z) {
  const [length, width] = [HEAD_LENGTH * z, HEAD_WIDTH * z];
  const [baseX, baseY] = [x - dx * length, y - dy * length];
  return PathBuilder.fill()
    .add_polygon([[x, y], [baseX - dy * width, baseY + dx * width], [baseX + dy * width, baseY - dx * width]], true)
    .build();
}

// Returns the issues and arrows on the chain through `key`: everything upstream of it and everything downstream.
// Returns each issue that the next stage narrows to, lit with the issues there that wait on it.
function bottlenecks(drawing) {
  const top = drawing.boxes.filter((box) => box.holds_up.length >= drawing.bottleneck_fan_out);
  const chains = top.map((box) => new Set([box.key, ...box.holds_up]));
  return {
    top: new Set(top.map((box) => box.key)),
    issues: new Set(chains.flatMap((chain) => [...chain])),
    arrows: new Set(drawing.arrows.filter((arrow) => chains.some((chain) => chain.has(arrow.from) && chain.has(arrow.to)))),
  };
}

// Returns a square button of the control bar, drawn inverted while `pressed`.
function button(c, id, label, onClick, pressed = false) {
  return cell(c, label).id(id).cursor_pointer()
    .when(pressed, (el) => el.bg(c.ink).text_color(c.ground))
    .hover((s) => s.bg(c.ink).text_color(c.ground))
    .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
    .on_click((_e, cx) => onClick(cx));
}

function cell(c, label) {
  return div().h(40).min_w(40).px(10).flex().items_center().justify_center().ml(-2)
    .border_2().border_color(c.ink).bg(c.ground).text_size(18).font_weight(700)
    .child(label);
}

function chain(arrows, key) {
  const upstream = reach(arrows, key, (arrow) => [arrow.to, arrow.from]);
  const downstream = reach(arrows, key, (arrow) => [arrow.from, arrow.to]);
  const within = (keys, arrow) => keys.has(arrow.from) && keys.has(arrow.to);
  return {
    issues: new Set([...upstream, ...downstream]),
    arrows: new Set(arrows.filter((arrow) => within(upstream, arrow) || within(downstream, arrow))),
  };
}

function reach(arrows, start, along) {
  const seen = new Set([start]);
  const pending = [start];
  while (pending.length) {
    const key = pending.pop();
    for (const arrow of arrows) {
      const [from, to] = along(arrow);
      if (from === key && !seen.has(to)) {
        seen.add(to);
        pending.push(to);
      }
    }
  }
  return seen;
}
