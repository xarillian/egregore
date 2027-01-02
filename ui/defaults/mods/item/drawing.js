// Draws what an issue waits for and how far it is.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { authorMark } from "./item.js";
import { conditionText, placeOf, STEPS } from "./work.js";
import { isQuiet } from "./waiting.js";

const ALL_SHARES = STEPS.reduce((sum, { share }) => sum + share, 0);

// The mark of who acts. The Inbox names an agent by its role.
export const markOf = (t, who) => authorMark(t, who === "agent" ? "servitor" : who);

// The mark of who a condition waits for, or nothing for one that asks nobody to act.
export const conditionMark = (t, condition) => (isQuiet(condition) ? [] : [div().flex_none().child(markOf(t, condition.waits_on))]);

// The bar of steps with `step` marked. `id` starts the ids of its parts.
export function stepBar(t, id, step, { line, gap, padding, textSize }) {
  const now = placeOf(step);
  return h_flex().id(`${id}-steps`).w_full().items_start().gap(gap).text_size(textSize).line_height(1.2)
    .children(STEPS.map(({ step, name, share }, at) => div().id(`${id}-step-${step}`).min_w(0).flex_shrink(1)
      .w(`${(100 * share) / ALL_SHARES}%`).pt(padding).border_t(line)
      .border_color(at < now ? t.solid : at === now ? t.yellow : t.border)
      .text_color(at === now ? t.foreground : t.muted)
      .when(at === now, (el) => el.font_semibold())
      .child(name)));
}

export function conditionList(t, id, conditions, { textSize }) {
  return v_flex().id(`${id}-conditions`).w_full().gap(3).text_size(textSize).children(conditions.map((condition) =>
    h_flex().w_full().items_start().gap(8)
      .child(div().flex_none().w(10).pt(6).children(conditionMark(t, condition)))
      .child(div().flex_1().min_w(0).child(conditionText(condition)))));
}
