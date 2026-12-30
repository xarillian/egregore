// Draws the merged pull requests that follow the last item.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { ageOf } from "./items.js";
import { issueLink } from "./item.js";

function mergedRow(t, merged, page) {
  const key = `#${merged.number}`;
  return h_flex().w_full().items_start().gap(12).py(8).border_b(1).border_color(t.border)
    .child(div().w(60).flex_none().text_color(t.muted).child("Merged"))
    .child(div().flex_1().min_w(0).child(merged.title))
    .child(h_flex().flex_none().text_color(t.muted)
      .child(issueLink(`merged-${merged.project}-${merged.number}`, key, merged.url, page))
      .child(`, ${ageOf(merged.merged_at, page.now)}`));
}

export function historyPage(t, merged, page, { empty }) {
  return [
    ...(empty ? [div().id("inbox-empty").mt(12).mb(18).text_size(page.narrow ? 28 : 34).line_height(1.08).font_semibold().child("Nothing needs you")] : []),
    v_flex().w_full().children(merged.map((row) => mergedRow(t, row, page))),
  ];
}
