// Draws the items of the Inbox that are no threads: a pull request held for the operator, and an issue that triage
// marked under-specified.
import { header, title, workBody, workLinks } from "./item.js";

export function workPage(t, item, page) {
  const { work, pages } = item;
  const { id, title: text } = work;
  return [
    header(t, {
      id, project: work.project, links: workLinks(t, "from", work, page), pinned: work.pinned,
      pin: (cx) => page.pinWork(work, cx), dismiss: (cx) => page.dismissWork(work, cx),
    }, page),
    title(id, text, pages, page.narrow),
    workBody(t, item),
  ];
}
