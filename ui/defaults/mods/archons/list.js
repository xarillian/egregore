// The list at the left: the aeon, the archons of this computer and of each project, and the form that adds one.
import { div, svg } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { archons } from "egregore";
import { terminals } from "herdr";
import { icon, mark } from "./controls.js";
import { partsOf, projects } from "./rows.js";
import { about, found, isAwake, refusedName } from "./states.js";

export const LIST_WIDTH = 250;

// What the daemon says of the archons, with the terminals of the window, in which their sessions are open.
export const archonsNow = () => ({ ...archons(), terminals: terminals() });

// A yellow triangle for an archon that is awake, and an outlined one for an archon that sleeps.
export function archonMark(t, isOn) {
  return isOn ? mark(t, "aeon") : svg("mods/archons/asleep.svg").size(11).flex_none().text_color(t.muted);
}

export class List {
  constructor(page) {
    this.page = page;
    // What the form that adds an archon holds, or null while it is closed.
    this.adding = null;
  }

  dot(isOn) {
    return div().when(isOn, el => el.id("dot").tooltip("Not saved").size(8).flex_none().rounded_full().bg(this.page.t.ring));
  }

  toggle() {
    this.adding = this.adding ? null : { project: null, text: "", error: null };
  }

  add() {
    const { page, adding } = this;
    adding.text = page.fields.typed("archon-name") ?? "";
    const name = adding.text.trim();
    adding.error = refusedName(page.v, adding.project, name);
    if (adding.error) return;
    const { project } = adding;
    this.adding = null;
    page.open(page.v.addArchon(project, name));
  }

  form() {
    const { t, v, controls } = this.page;
    const places = [[null, "Global"], ...projects(v)];
    const { project, text, error } = this.adding;
    return v_flex().w_full().px(14).pb(12).gap(6)
      .child(controls.text("archon-name", { value: text, placeholder: "Name", adds: true, commit: () => this.add() }, el => el.w_full()))
      .child(controls.select("archon-place", places, project, picked => { this.adding.project = picked; }, { width: this.page.listWidth - 28, label: "Where" }))
      .when(error !== null, el => el.child(div().id("archon-refused").px(12).py(6).bg(t.raised).border_l_6().border_color(t.red).text_size(14).child(error ?? "")))
      .child(h_flex().gap(4).child(controls.choice("archon-add", "Add", true, () => this.add())).child(controls.button("archon-cancel", "Cancel", () => this.toggle())));
  }

  item(archon, read) {
    const { t, v, controls, at } = this.page;
    const isOpen = archon.full_name === at;
    const mail = found(read, archon).activity?.mail.length ?? 0;
    const line = controls.press(`archon-${archon.full_name}`, () => this.page.open(archon.full_name)).aria_selected(isOpen)
      .w_full().pl(16).pr(14).py(8).flex().items_start().gap(12).hover(s => s.bg(t.hover))
      .child(div().mt(6).flex_none().child(archonMark(t, archon.isAeon || isAwake(read, archon))))
      .child(v_flex().flex_1().min_w(0).child(div().font_medium().child(archon.name))
        .child(div().text_size(14).line_height(1.35).text_color(t.muted).truncate().child(about(v, archon))))
      .when(mail > 0, el => el.child(div().id(`mail-count-${archon.full_name}`).tooltip("In its mailbox").flex_none().text_size(14).when(isOpen, el => el.font_semibold()).child(String(mail))))
      .when(!isOpen && v.isArchonChanged(archon), el => el.child(div().mt(6).child(this.dot(true))));
    return v_flex().w_full().child(line).children(isOpen ? partsOf(archon).map(part => this.part(archon, part)) : []);
  }

  part(archon, [id, name]) {
    const { t, controls, part } = this.page;
    const on = id === part;
    return controls.press(`part-${id}`, () => this.page.show(id)).aria_selected(on).w_full().pl(38).pr(14).py(7).flex().items_center().gap(12)
      .when(on, el => el.bg(t.solid).text_color(t.solid_foreground)).when(!on, el => el.hover(s => s.bg(t.hover)))
      .child(div().flex_1().min_w(0).child(name)).child(this.dot(this.page.isPartChanged(archon, id)));
  }

  draw() {
    const { t, v, controls } = this.page;
    const read = archonsNow();
    const group = ({ project }) => {
      const placed = v.archons(project);
      const name = project === null ? "Global" : v.shortName(project);
      return placed.length ? [div().px(16).pt(16).pb(4).text_size(14).font_medium().text_color(t.muted).child(name), ...placed.map(archon => this.item(archon, read))] : [];
    };
    return v_flex().id("archons-list").w(this.page.listWidth).flex_none().h_full().py(14).border_r_1().border_color(t.border).overflow_y_scroll()
      .child(h_flex().w_full().items_center().pl(16).pr(10).pb(10).child(div().flex_1().text_size(18).font_semibold().child("Archons"))
        .child(controls.press("archon-new", () => this.toggle(), { title: "Add an archon" }).p(5).hover(s => s.bg(t.hover)).child(icon("plus"))))
      .children(this.adding ? [this.form()] : [])
      .child(this.item(v.aeon(), read)).children(v.places().flatMap(group));
  }
}
