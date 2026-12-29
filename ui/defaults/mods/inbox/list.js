// Draws the list beside the feed: one row for each item, which can be answered there too.
import { div, svg } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { ageOf } from "./items.js";
import { answerButtons, authorMark, issueLink, pressable, textButton } from "./item.js";

function tail(t, item, page) {
  const { thread, subject, pages } = item;
  return h_flex().flex_none().ml_auto().text_color(t.muted).whitespace_nowrap()
    .when(Boolean(subject), (el) => el.child(issueLink(`row-issue-${thread.id}`, subject.issue, pages.get(subject.issue))).child(", "))
    .child(ageOf(thread.last_activity_at, page.now));
}

function buttons(t, item, page, fill) {
  const { thread, open, asks } = item;
  if (open.length) return answerButtons(t, "row", open[0], page, thread, fill);
  if (asks) return [];
  return [textButton(t, `row-dismiss-${thread.id}`, { label: "Dismiss", state: page.state, fill }, (cx) => page.dismiss(thread, cx))];
}

function row(t, item, page) {
  const { thread } = item;
  const current = page.current === thread.id;
  const title = pressable(t, `row-title-${thread.id}`, "enabled", (cx) => page.choose(thread, cx))
    .w_full().m(-2).text_size(16).line_height(1.3).font_semibold().hover((s) => s.underline())
    .when(thread.pinned, (el) => el.pr(28))
    .child(div().w_full().child(thread.title));
  return h_flex().id(`row-${thread.id}`).relative().w_full().items_start().gap(14).px(20).py(14)
    .border_b(1).border_color(t.border)
    .when(current, (el) => el.bg(t.raised).child(div().id(`current-${thread.id}`).absolute().left(0).top(0).bottom(0).w(5).bg(t.solid)))
    .child(div().flex_none().pt(6).child(authorMark(t, thread.author_role)))
    .child(v_flex().flex_1().min_w(0).relative()
      .child(title)
      .when(thread.pinned, (el) => el.child(div().id(`pinned-${thread.id}`).absolute().right(0).top(0).tooltip("Pinned")
        .child(svg("mods/inbox/pin.svg").size(18))))
      .child(h_flex().w_full().mt(8).flex_wrap().items_center().gap(6)
        .children(buttons(t, item, page, current ? t.background : t.raised))
        .child(tail(t, item, page))));
}

export const listRows = (t, items, page) => items.map((item) => row(t, item, page));
