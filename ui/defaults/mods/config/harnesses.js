// Global's Harnesses page: what each role runs on, and the settings of each harness.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { HARNESSES, SLOTTED, harnessCells, harnessName, hasSlots, slotCells } from "./settings.js";

const WIDTHS = { Harness: 121, Model: 158, "Default model": 158, Effort: 100, "Context limit": 109, "Slots (Day)": 96, "Slots (Night)": 96, "Nudge after": 128 };
const NAME = 104;

export class Harnesses {
  constructor(page) {
    this.page = page;
  }

  table(id, name, heads, rows) {
    const { t } = this.page;
    const line = () => h_flex().flex_none().items_center().border_b_1().border_color(t.border).gap(10);
    return div().id(id).w_full().mb(12).overflow_x_scroll().child(v_flex().flex_none()
      .child(line().text_color(t.muted).py(5).child(div().w(NAME).flex_none().child(name)).children(heads.map(cell => div().w(WIDTHS[cell.name]).flex_none().child(cell.name))))
      .children(rows.map(({ first, cells }) => line().py(7).child(div().w(NAME).flex_none().font_semibold().child(first)).children(cells.map(cell => this.cell(cell))))));
  }

  cell(cell) {
    const { t, controls, v } = this.page;
    const shown = cell.slot ? this.slotShown(cell) : controls.shown(cell, null);
    const refusal = shown.refusal;
    return v_flex().w(WIDTHS[cell.name]).flex_none().pb(3).border_b_3().border_color(shown.isChanged ? t.ring : `${t.background.slice(0, 7)}00`)
      .child(div().id(`cell-${shown.id}`).tooltip(shown.title).text_color(shown.own ? t.foreground : t.muted)
        .child(controls.draw(`set-global-${shown.id}`, { ...cell, isCompact: true, width: ["model", "menu"].includes(cell.type) ? WIDTHS[cell.name] : undefined }, shown, shown.set)))
      .when(Boolean(refusal), el => el.child(div().text_size(13).text_color(t.red_text).child(refusal ?? "")));
  }

  slotShown(cell) {
    const { controls, v } = this.page;
    const { slot, field } = cell;
    const { path } = v.livePlace(null);
    const value = slot.fields[field] ?? null;
    return { id: `role_slots-${slot.index}-${field}`, title: `role_slots.${field}\n${path}`, value, own: value !== null,
      isChanged: slot.isNew || v.changes().some(({ path: at, key }) => at === path && key?.[0] === "role_slots" && key[1] === slot.index && key[2] === field),
      refusal: v.refusal(path, ["role_slots", slot.index, field]) ?? (field === "harness" ? v.refusal(path, ["role_slots", slot.index]) : null),
      set: next => controls.slot(cell, next) };
  }

  roles() {
    const { t, v, controls } = this.page;
    return SLOTTED.flatMap(([role, name]) => {
      const slots = v.slots().filter(slot => slot.fields.role === role);
      const add = () => controls.press(`add-harness-${role}`, () => this.add(role, slots), { label: `Add a harness for ${name}` })
        .text_size(13).font_normal().text_color(t.muted).underline().hover(s => s.text_color(t.foreground)).child("Add harness");
      if (!slots.length) return [{ first: v_flex().items_start().child(name).child(add()), cells: [] }];
      return slots.map((slot, i) => ({
        first: v_flex().items_start().child(h_flex().w_full().items_center().justify_between().child(name).when(slots.length > 1, el => el.child(controls.iconButton(`remove-slot-${slot.index}`, "x", "Remove", () => v.removeSlot(slot), { label: `Remove harness ${i + 1} of ${name}` })))).when(i === slots.length - 1, el => el.child(add())),
        cells: slotCells(v, slot),
      }));
    });
  }

  add(role, slots) {
    const used = slots.map(slot => slot.fields.harness);
    const [harness] = HARNESSES.find(([id]) => !used.includes(id)) ?? HARNESSES[0];
    this.page.v.addSlot({ role, harness, daytime_slots: 1, nighttime_slots: 1 });
  }

  draw() {
    const { v, controls } = this.page;
    const [first] = v.slots();
    const heads = slotCells(v, first ?? { index: 0, fields: { harness: "claude" } });
    const used = [...new Set(v.slots().filter(slot => SLOTTED.some(([role]) => role === slot.fields.role)).map(slot => slot.fields.harness))];
    const idle = used.filter(harness => !hasSlots(v, harness));
    return [
      this.table("role-table", "Role", heads, this.roles()),
      ...idle.map(harness => controls.alert(`${harnessName(harness)} has no slots, so no role can run on it. Add slots in the table below.`)),
      controls.help("roles-help", "A role can run on several harnesses at the same time, and their slots add up. Each new agent starts on the first one with a free slot."),
      div().h(10),
      controls.help("limits-help", "When a session reaches its context limit, in thousands of tokens, the harness replaces the earlier messages with a summary. A role uses the limit of its harness until you change it. Claude Code accepts 100k to 1,000k."),
      div().h(24),
      this.table("harness-table", "Harness", harnessCells("claude"), HARNESSES.map(([harness, name]) => ({ first: name, cells: harnessCells(harness) }))),
    ];
  }
}
