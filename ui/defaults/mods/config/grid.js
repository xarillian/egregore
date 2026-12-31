// A table of settings: a line for each harness or role, and a control in each cell.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";

const WIDTHS = { Harness: 121, Model: 158, "Default model": 158, Effort: 100, "Context limit": 109, "Slots (Day)": 96, "Slots (Night)": 96, "Nudge after": 128, "Reviewed by": 128 };
const NAME = 104;

// The table called `name` for the settings of `place`. `heads` are the cells whose names head the columns.
export function grid(page, id, { name, heads, rows, place = null }) {
  const { t } = page;
  const line = () => h_flex().flex_none().items_center().border_b_1().border_color(t.border).gap(10);
  return div().id(id).w_full().mb(12).overflow_x_scroll().child(v_flex().flex_none()
    .child(line().text_color(t.muted).font_medium().py(5).child(div().w(NAME).flex_none().child(name)).children(heads.map(cell => div().w(WIDTHS[cell.name]).flex_none().child(cell.name))))
    .children(rows.map(({ first, cells }) => line().py(7).child(div().w(NAME).flex_none().font_semibold().child(first)).children(cells.map(cell => gridCell(page, cell, place))))));
}

export function gridCell(page, cell, place = null) {
  const { t, controls } = page;
  if (cell.type === "blank") return div().w(WIDTHS[cell.name]).flex_none();
  const shown = controls.shown(cell, place);
  const refusal = shown.refusal;
  return v_flex().w(WIDTHS[cell.name]).flex_none().pb(3).border_b_3().border_color(shown.isChanged ? t.ring : `${t.background.slice(0, 7)}00`)
    .child(div().id(`cell-${shown.id}`).tooltip(shown.title).text_color(shown.own ? t.foreground : t.muted)
      .child(controls.draw(`set-${place ?? "global"}-${shown.id}`, { ...cell, isCompact: true, width: ["model", "menu"].includes(cell.type) ? WIDTHS[cell.name] : undefined }, shown, shown.set)))
    .when(Boolean(refusal), el => el.child(div().text_size(13).text_color(t.red_text).child(refusal ?? "")));
}
