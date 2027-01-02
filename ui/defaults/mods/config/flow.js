// The Workflow page: every step that an issue passes through, and the settings and prompts of the selected one.
import { PathBuilder, div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { work } from "egregore";
import { mark } from "./controls.js";
import { run, setShared, shared } from "herdr";
import { withParts } from "./prompts.js";
import { APPROVAL, ASK_AFTER_STALLS, backlogRow, pageWarning, pages, rowsOf } from "./settings.js";
import { CHART, NODE, STEPS, acts, arrows, corner, counts, nameOf, promptsOf, watched } from "./steps.js";

const HEAD = 7;
const ACTORS = [["egregore", "egregore"], ["aeon", "Aeon"], ["agent", "Agent"], ["you", "User"]];
// The page is too narrow for the details beside the chart below this width.
const WIDE = 900;

function arrowPath(points) {
  const path = PathBuilder.stroke(1.5);
  points.forEach(([x, y], i) => i ? path.line_to(x, y) : path.move_to(x, y));
  const [[fromX, fromY], [x, y]] = points.slice(-2);
  const [dx, dy] = [Math.sign(x - fromX), Math.sign(y - fromY)];
  // The two strokes of the head go back from its tip.
  const [backX, backY] = [x - dx * HEAD, y - dy * HEAD];
  return path.move_to(backX - dy * 5, backY - dx * 5).line_to(x, y).line_to(backX + dy * 5, backY + dx * 5).build();
}

function outline(width, height) {
  return PathBuilder.stroke(2).dash_array([4, 4]).move_to(1, 1).line_to(width - 1, 1).line_to(width - 1, height - 1).line_to(1, height - 1).close().build();
}

// Opens the Filter panel of Home, which has a draft of its own, on a project that is saved. Home follows each new `at`, so
// asking for the same project again works too.
function openFilter(project) {
  setShared("home.filter", { project, at: (shared("home.filter")?.at ?? 0) + 1 });
  run("page.open", { name: "Home" });
}

export class Flow {
  constructor(page) {
    this.page = page;
  }

  legend() {
    const { t } = this.page;
    return h_flex().flex_wrap().gap(16).text_color(t.muted).children(ACTORS.map(([who, name]) => h_flex().items_center().gap(7).child(mark(t, who)).child(name)));
  }

  canvas(path, color, width, height) {
    return globalThis.window.paint_path(path, color).absolute().top(0).left(0).w(width).h(height);
  }

  node(step, waiting) {
    const { t, v, place, ui, controls } = this.page;
    const [x, y] = corner(step);
    const isOff = step.isOff(v, place);
    const isShown = (ui.node ?? STEPS[0].id) === step.id;
    const name = nameOf(step, v, place);
    const { who } = acts(step, v, place);
    const color = isShown ? t.solid_foreground : isOff ? t.muted : t.foreground;
    return controls.press(`node-${step.id}`, () => { ui.node = step.id; ui.prompt = null; }, { label: `${name}${isOff ? ", off" : ""}` })
      .absolute().left(x).top(y).w(NODE.width).h(NODE.height).px(12).flex().items_center().gap(10).text_color(color).aria_selected(isShown)
      .bg(isShown ? t.solid : isOff ? t.background : t.raised).when(!isShown, el => el.hover(s => s.bg(t.hover)))
      .when(isOff && !isShown, el => el.child(this.canvas(outline(NODE.width, NODE.height), t.border, NODE.width, NODE.height)))
      .child(h_flex().flex_none().min_w(10).gap(4).when(isOff, m => m.opacity(0.4)).children(who.map(actor => mark(t, actor, { isOnSolid: isShown }))))
      .child(div().flex_1().min_w(0).truncate().child(name))
      .when(waiting > 0, el => el.child(div().font_semibold().child(String(waiting))));
  }

  chart() {
    const { t, v, place } = this.page;
    const now = work();
    const here = place !== null && now.running ? counts(now.issues, place) : {};
    return div().id("workflow").relative().flex_none().w(CHART.width).h(CHART.height)
      .children(arrows(v, place).map(points => this.canvas(arrowPath(points), t.muted, CHART.width, CHART.height)))
      .children(STEPS.map(step => this.node(step, here[step.id] ?? 0)));
  }

  rows(step) {
    const { v, place, ui } = this.page;
    if (step.page) return rowsOf(v, place, pages(place).find(page => page.id === step.page), ui);
    if (step.id === "specreview") return step.isOff(v, place) ? [] : [APPROVAL(v, place)];
    if (step.id === "backlog") return [backlogRow(v, place)].filter(Boolean);
    if (step.id === "stall") {
      const nudges = watched(v).map(([harness, name]) => ({ name: `Nudge ${name} after`, key: ["harnesses", harness, "stall_minutes"], type: "num", def: 30, unit: "min", by: 5 }));
      return [...nudges, ASK_AFTER_STALLS].map(row => ({ ...row, on: "computer" }));
    }
    return [];
  }

  details() {
    const { t, v, place, ui, controls, prompts } = this.page;
    const step = STEPS.find(step => step.id === ui.node) ?? STEPS[0];
    const kind = pages(place).find(page => page.id === step.page)?.rules ?? null;
    const count = kind ? v.rules(place, kind).length : 0;
    const one = kind === "lints" ? "lint" : "rule";
    const warning = pageWarning(v, place, step.page);
    const { what } = acts(step, v, place);
    const sent = withParts(promptsOf(step, v, place));
    return v_flex().id("step").flex_1().min_w(280).max_w(this.isWide() ? 520 : 860)
      .child(div().text_size(18).font_semibold().child(nameOf(step, v, place)))
      .when(Boolean(what), el => el.child(div().mt(6).mb(10).line_height(1.5).child(what)))
      .when(place !== null && step.isOff(v, place), el => el.child(div().mb(10).text_color(t.muted).child(`Off in ${this.page.shortName(place)}.`)))
      .when(warning !== null, el => el.child(controls.alert(warning ?? "")))
      .when(step.id === "queue" && place !== null, el => el.child(this.filterLink()))
      .children(this.rows(step).map(row => controls.row(row, { isStacked: true })))
      .when(kind !== null, el => el.child(h_flex().mt(12).child(controls.button("step-rules", `${count} ${one}${count === 1 ? "" : "s"}`, () => this.page.go(place, step.page)))))
      .when(sent.length > 0, el => el.child(div().mt(22).mb(4).text_size(16).font_semibold().child("Prompts")).children(sent.map(prompt => prompts.row(prompt))));
  }

  filterLink() {
    const { t, v, place, controls } = this.page;
    if (!v.live.some(({ project }) => project === place)) return div().id("filter-unsaved").text_color(t.muted).child("Save the project to set its filter.");
    return h_flex().child(controls.button("open-filter", "Open the filter", () => openFilter(place)));
  }

  isWide() {
    return this.page.mainWidth >= WIDE;
  }

  draw() {
    const isWide = this.isWide();
    return [h_flex().w_full().items_start().gap(32).when(!isWide, el => el.flex_col()).child(div().id("chart").flex_none().max_w("100%").overflow_x_scroll().child(this.chart())).child(this.details())];
  }
}
