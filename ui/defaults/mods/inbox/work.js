// Draws the items of the Inbox that are no threads: a pull request held for the operator, and an issue that triage
// marked under-specified.
import { header, title, workBody } from "./item.js";

export function workPage(t, item, page) {
  const { work, pages } = item;
  const { id, title: text } = work;
  return [
    header(t, {
      id, subject: { project: work.project, issue: work.key }, url: work.url, pinned: work.pinned,
      pin: (cx) => page.pinWork(work, cx), dismiss: (cx) => page.dismissWork(work, cx),
    }, page),
    title(id, text, pages, page.narrow),
    workBody(t, item),
  ];
}
