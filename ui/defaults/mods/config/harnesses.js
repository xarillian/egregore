// Global's Harnesses page: what each role runs on, and the settings of each harness.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { grid } from "./grid.js";
import { HARNESSES, SLOTTED, harnessCells, harnessName, hasSlots, slotCells } from "./settings.js";

export class Harnesses {
  constructor(page) {
    this.page = page;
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
      grid(this.page, "role-table", { name: "Role", heads, rows: this.roles() }),
      ...idle.map(harness => controls.alert(`${harnessName(harness)} has no slots, so no role can run on it. Add slots in the table below.`)),
      controls.help("roles-help", "A role can run on several harnesses at the same time, and their slots add up. Each new agent starts on the first one with a free slot."),
      div().h(10),
      controls.help("limits-help", "When a session reaches its context limit, in thousands of tokens, the harness replaces the earlier messages with a summary. A role uses the limit of its harness until you change it. Claude Code accepts 100k to 1,000k."),
      div().h(24),
      grid(this.page, "harness-table", { name: "Harness", heads: harnessCells("claude"), rows: HARNESSES.map(([harness, name]) => ({ first: name, cells: harnessCells(harness) })) }),
    ];
  }
}
