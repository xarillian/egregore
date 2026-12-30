// Draws the items of the Inbox that are no threads: a pull request held for the operator, and an issue that triage
// marked under-specified.
import { div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { barFrame, copy, header, markdown, monospace, textButton, title } from "./item.js";
import { openText, reasonList, sizeText, workText } from "./items.js";

function changed(t, size) {
  const { added, removed } = sizeText(size);
  return h_flex().gap(12).font_family(monospace()).text_size(20).font_semibold()
    .child(div().text_color(t.ansi2).child(added))
    .child(div().text_color(t.red_text).child(removed));
}

export function workPage(t, item, page) {
  const { work, pages } = item;
  const { id, title: text, reasons, size } = work;
  return [
    header(t, {
      id, subject: { project: work.project, issue: work.key }, url: work.url, pinned: work.pinned,
      pin: (cx) => page.pinWork(work, cx), dismiss: (cx) => page.dismissWork(work, cx),
    }, page),
    title(id, text, pages, page.narrow),
    copy(item, workText(work)).id(`work-${id}`)
      .when(reasons.length > 0, (el) => el.child(
        div().id(`reasons-${id}`).child(markdown(`reasons-text-${id}`, reasonList(reasons), pages))))
      .when(Boolean(size), (el) => el.child(changed(t, size).id(`size-${id}`))),
  ];
}

// The one answer to the item, which the web page takes. It works without the daemon.
export function openButton(t, place, work, page) {
  if (!work.url) return [];
  const label = openText(work);
  return [textButton(t, `${place}-open-${work.id}`, { label, main: true, state: "enabled" }, (cx) => page.openWork(work, cx))];
}

export const workBar = (t, { work }, page) => barFrame(t, page).min_h(60).children(openButton(t, "bar", work, page));
