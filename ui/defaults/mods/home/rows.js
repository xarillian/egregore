// Draws one issue of the queue: a short row, and what a click on its title opens under it.
import { div } from "gpui-kit";
import { Button, h_flex, v_flex } from "gpui-base";
import { workForOperator } from "egregore";
import { act, issueActs } from "./acts.js";
import { conditionList, conditionMark, stepBar } from "./drawing.js";
import { issueLink, openLink, openThread, pressable, textButton } from "./item.js";
import { sizeText } from "./items.js";
import { inQueue } from "./queue.js";
import { answerableWork, can, conditionText, firstCondition, has } from "./work.js";
import { isWaitingForOperator } from "./waiting.js";

const STEP_BAR = { line: 5, gap: 3, padding: 3, textSize: 13 };

// What the issue waits for. Text that waits for the operator opens the thread that asks.
function condition(t, issue, page) {
  const first = firstCondition(issue.conditions);
  if (!first) return [];
  const text = conditionText(first);
  const waits = isWaitingForOperator(first);
  const thread = waits ? page.threadOf(issue) : null;
  const shown = thread
    ? Button.new(`queue-thread-${issue.id}`).tooltip(thread.title).cursor_pointer().underline().on_click(() => openThread(thread.id))
    : div().id(`queue-condition-${issue.id}`);
  return [
    ...conditionMark(t, first),
    shown.min_w(0).line_height(1.7).truncate().when(waits, (el) => el.text_color(t.red_text)).child(text),
  ];
}

// The buttons under an open row that act on the issue or on its held pull request: `before` and after the one that opens
// its page.
function answers(issue, work, page) {
  const acts = ({ action, options }) => (cx) => act(page, issue, { action, options }, cx);
  const starts = can(issue, "start") && has(issue, "under_specified");
  return {
    before: [
      ...(work?.kind === "held_pull_request" ? [{ id: "approve", label: "Approve", main: true, press: (cx) => page.approveWork(work, cx) }] : []),
      ...(starts ? [{ id: "start", label: "Start anyway", main: true, press: acts({ action: "start", options: { skip: ["triage"] } }) }] : []),
    ],
    after: can(issue, "removeFromQueue") ? [{ id: "remove", label: "Remove", press: acts({ action: "removeFromQueue" }) }] : [],
  };
}

function changedLines(t, id, size) {
  const { added, removed } = sizeText(size);
  return div().id(`queue-size-${id}`).text_size(14).text_color(t.muted).mb(10).child(`${added} ${removed}`);
}

function opened(t, issue, page) {
  const { id, step, conditions, url } = issue;
  const button = (name, { label, main, state }, press) =>
    textButton(t, `queue-${name}-${id}`, { label, main, state, fill: t.background }, press).px(7).py(2).text_size(14);
  const answer = (one) => button(one.id, { ...one, state: page.state }, one.press);
  const work = answerableWork(workForOperator().work, id);
  const { before, after } = answers(issue, work, page);
  return v_flex().id(`queue-more-${id}`).w_full()
    .child(stepBar(t, `queue-${id}`, step, STEP_BAR).mt(12).mb(8))
    .when(conditions.length > 1, (el) => el.child(conditionList(t, `queue-${id}`, conditions, { textSize: 14 }).mb(10)))
    .when(Boolean(work?.size), (el) => el.child(changedLines(t, id, work.size)))
    .child(h_flex().w_full().flex_wrap().gap(6)
      .children(before.map(answer))
      .child(button("open", { label: "Open", state: url ? "enabled" : "disabled" }, (cx) => openLink(url, cx)))
      .children(after.map(answer)));
}

export function queueRow(t, issue, page) {
  const { id, title, labels, url } = issue;
  const isOpen = page.openRow === id;
  const { labels: showsLabels, number: showsNumber } = page.queue;
  return v_flex().id(`queue-row-${id}`).w_full().flex_none().px(14).py(9).border_b(1).border_color(t.border)
    .when(isOpen, (el) => el.bg(t.raised))
    .hover((s) => s.bg(t.raised))
    .child(pressable(t, `queue-title-${id}`, "enabled", (cx) => page.toggleRow(id, cx)).w_full().m(-2)
      .text_size(15.5).line_height(1.3)
      .when(!inQueue(issue), (el) => el.text_color(t.muted))
      .child(div().w_full().child(title ?? page.keyOf(issue))))
    .when(showsLabels && labels.length > 0, (el) => el.child(div().id(`queue-labels-${id}`).w_full().text_size(13).text_color(t.muted).child(labels.join(", "))))
    .child(h_flex().w_full().min_h(28).mt(5).items_center().gap(7).text_size(14)
      .children(condition(t, issue, page))
      .when(showsNumber, (el) => el.child(div().flex_none().text_color(t.muted).child(issueLink(`queue-number-${id}`, page.keyOf(issue), url, page))))
      .child(issueActs(t, "queue", issue, page)))
    .when(isOpen, (el) => el.child(opened(t, issue, page)));
}
