// The Archons page: the aeon and every archon, with what each does now and all of its settings.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { home } from "herdr";
import { Activity } from "./activity.js";
import { mono } from "./controls.js";
import { Divider } from "./divider.js";
import { Header } from "./header.js";
import { LIST_WIDTH, List } from "./list.js";
import { SettingsPage } from "./page.js";
import { withParts } from "./prompts.js";
import { PARTS, partsOf, rowsOf } from "./rows.js";
import { shipped } from "./shipped.js";

const AEON = "aeon";
// The widths of the page at which the mailbox gets narrower, and at which it moves above the settings.
const NARROW = 1248;
const STACKED = 898;
// How often the page draws again, because it shows ages and the time to the next wake.
const REFRESH = 30000;
const AEON_NOTE = "egregore adds this text to the end of the prompt that starts the aeon. The aeon reads a change the next time it starts.";

export default class Archons extends SettingsPage {
  init(_window, cx) {
    this.start(cx);
    // The full name of the archon that the page shows, and which of its pages.
    this.at = AEON;
    this.part = PARTS[0][0];
    this.listDivider = new Divider("list", "left", { rest: 420 });
    this.activityDivider = new Divider("activity", "right", { rest: 320 });
    this.list = new List(this);
    this.header = new Header(this);
    this.activity = new Activity(this);
    cx.spawn(async cx => {
      for (;;) {
        await cx.sleep(REFRESH);
        cx.notify();
      }
    });
  }

  open(name) {
    this.at = name;
    this.list.adding = null;
    this.show(PARTS[0][0]);
  }

  show(part) {
    this.part = part;
    this.ui.prompt = this.ui.server = this.ui.serverError = null;
    this.scroll.scroll_to_item(0);
  }

  // Shows the archon that the sidebar asked for.
  followOpen() {
    const open = this.takeOpen("archons.open");
    if (open) this.open(open.name);
  }

  // The archon that the page shows. The aeon takes the place of one that is gone.
  shown() {
    const found = this.v.places().flatMap(({ project }) => this.v.archons(project)).find(({ full_name }) => full_name === this.at);
    if (!found) this.at = AEON;
    const archon = found ?? this.v.aeon();
    if (!partsOf(archon).some(([part]) => part === this.part)) this.part = PARTS[0][0];
    return archon;
  }

  isPartChanged(archon, part) {
    // Reading the rows of every part is slow, and each redraw asks for each part.
    if (!this.v.draft.size) return false;
    if (part === "instructions" && this.v.changes().some(({ path }) => path === archon.prompt.path)) return true;
    return rowsOf(this.v, archon, part).some(row => this.controls.shown(row, null).isChanged);
  }

  // Draws ---------------------------------------------------------------------

  // A path from the folder of its project, or from the person's home.
  shortPath(project, path) {
    const [folder, name] = project === null ? [home(), "~"] : [this.v.livePlace(project).root, this.v.shortName(project)];
    return path.startsWith(`${folder}/`) ? `${name}${path.slice(folder.length)}` : path;
  }

  // The prompt of an archon, or the text that the aeon gets after its own.
  editor(archon) {
    const { t, v, controls } = this;
    const instructions = ["aeon", "instructions"];
    const { value, path, refusal, commit } = archon.isAeon
      ? { value: v.value(null, instructions) ?? "", path: archon.path, refusal: v.refusal(archon.path, instructions), commit: text => v.set(null, instructions, text || null) }
      : { value: v.promptOf(archon) ?? "", path: archon.prompt.path, refusal: v.refusal(archon.prompt.path), commit: text => v.setPrompt(archon, text) };
    return v_flex().w_full().max_w(860).mb(18)
      .child(h_flex().w_full().items_center().gap(8).mb(6).child(div().flex_1().text_size(18).font_semibold().child(archon.isAeon ? "Custom instructions" : "Instructions"))
        .child(mono(div().min_w(0).truncate()).text_size(13).text_color(t.muted).child(this.shortPath(archon.project, path))))
      .child(controls.lines(`prompt-${archon.full_name}`, { value, isCode: true, live: true, rows: archon.isAeon ? 3 : 8, grows: 20, commit }).min_h(archon.isAeon ? 90 : 200))
      .when(refusal !== null, el => el.child(div().id("prompt-refusal").mt(6).text_color(t.red_text).child(refusal ?? "")))
      .when(Boolean(archon.isAeon), el => el.child(div().mt(8).child(controls.help("aeon-note", AEON_NOTE))));
  }

  // What stands below the rows of the first page: the aeon's prompts, and how to be without the archon.
  foot(archon) {
    const { v, controls } = this;
    if (!archon.isAeon) return [div().mt(28).child(controls.button("archon-remove", "Remove archon", () => { v.removeArchon(archon); this.at = AEON; }))];
    const names = shipped().prompts.filter(prompt => prompt.reader === "aeon").map(prompt => prompt.name);
    return [controls.heading("Prompts").mt(28), ...withParts(names).map(prompt => this.prompts.row(prompt)),
      div().mt(28).child(controls.button("aeon-off", "Turn off", () => v.turnAeonOff()))];
  }

  settings(archon) {
    const { controls, v, part } = this;
    const rows = rowsOf(v, archon, part).map(row => controls.row(row, { place: null }));
    if (part !== PARTS[0][0]) return [div().mb(4).text_size(20).font_semibold().child(PARTS.find(([id]) => id === part)[1]), ...rows];
    return [this.editor(archon), ...rows, ...this.foot(archon)];
  }

  detail() {
    const { t, v } = this;
    if (!v.live.length) return [div().text_color(t.muted).child(v.error ?? "Reading the config files…")];
    const archon = this.shown();
    const head = this.header.draw(archon);
    if (archon.isAeon && !v.isAeonOn()) {
      return [...head, div().max_w(650).mb(14).text_color(t.muted).child("The aeon does not run on this computer. Turn it on to talk with it, and to have it watch every agent."),
        div().child(this.controls.choice("aeon-on", "Turn on", true, () => v.turnAeonOn()))];
    }
    const hasActivity = this.part === PARTS[0][0] && !archon.isAeon && !archon.isNew;
    if (!hasActivity) return [...head, ...this.settings(archon)];
    const settings = v_flex().flex_1().min_w(0).max_w(860).children(this.settings(archon));
    if (this.width <= STACKED) return [...head, v_flex().w_full().gap(20).child(div().w_full().max_w(860).child(this.activity.draw(archon))).child(settings)];
    const isNarrow = this.width <= NARROW;
    const activityWidth = this.activityDivider.size(isNarrow ? 250 : 290, this.mainWidth);
    return [...head, h_flex().relative().w_full().items_start().justify_between().gap(isNarrow ? 32 : 44).child(settings)
      .child(div().w(activityWidth).flex_none().child(this.activity.draw(archon))).child(this.activityDivider.draw())];
  }

  render() {
    this.beginDraw();
    this.followOpen();
    this.listWidth = this.listDivider.size(LIST_WIDTH, this.width);
    this.mainWidth = this.width - this.listWidth - 64;
    // The archon is settled before the list marks it.
    const detail = this.detail();
    return this.frame("archons")
      .child(h_flex().relative().flex_1().min_h(0).w_full().items_start().children(this.v.live.length ? [this.list.draw()] : [])
        .child(v_flex().id("archons-main").flex_1().min_w(0).h_full().overflow_y_scrollbar().track_scroll(this.scroll).px(32).pt(24).pb(40).children(detail))
        .children(this.v.live.length ? [this.listDivider.draw()] : []))
      .child(this.savebar.draw());
  }
}
