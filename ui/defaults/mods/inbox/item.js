// Draws one item of the Inbox: its page, and the bar with its answer buttons and its reply field.
import { div, svg } from "gpui-kit";
import { Button, h_flex, Input, Link, TextView, v_flex } from "gpui-base";
import { pages, work } from "egregore";
import { run, setShared, settings, shared } from "herdr";
import { 
  ageOf, answerName, bodyOf, choicesOf, diffNote, diffRuns, linkIssues, linkTitle, nameOf, reasonList, sizeText,
  workText,
} from "./items.js";
import { markMentions } from "./mentions.js";

const DISABLED = 0.45;
export const COPY_WIDTH = 646;
const CLEAR = "#00000000";

export const monospace = () => settings().font_family ?? "JetBrains Mono";

export function authorMark(t, role) {
  const mark = div().size(10).flex_none();
  if (role === "servitor") return mark.rounded_full().bg(t.working);
  if (role === "aeon" || role === "archon") return svg("mods/sheet-side/triangle.svg").size(10).flex_none().text_color(t.yellow);
  if (role === "operator") return mark.bg(t.red);
  return mark.rounded_full().border(2).border_color(t.muted);
}

// A tab stop with a ring that takes no room. A second click of a double click does nothing.
export function pressable(t, id, state, press) {
  return Button.new(id)
    .flex_none()
    .line_height(1.4)
    .border(2)
    .border_color(CLEAR)
    .focus((s) => s.border_color(t.ring))
    .when(state === "disabled", (el) => el.opacity(DISABLED))
    .when(state !== "disabled", (el) =>
      el.cursor_pointer().on_click((event, cx) => {
        if (event.click_count <= 1) press(cx);
      }),
    );
}

export function textButton(t, id, { label, main = false, state, fill = t.raised }, press) {
  return pressable(t, id, state, press)
    .px(8)
    .py(3)
    .flex()
    .items_center()
    .whitespace_nowrap()
    .bg(main ? t.solid : fill)
    .text_color(main ? t.solid_foreground : t.foreground)
    .when(main, (el) => el.font_semibold())
    .when(!main && state !== "disabled", (el) => el.hover((s) => s.bg(t.hover)))
    .child(label);
}

// `from` is the mod whose folder has the icon.
export function iconButton(t, id, { from = "inbox", icon, label, on = false, state }, press) {
  return pressable(t, id, state, press)
    .p(3)
    .tooltip(label)
    .accessibility_label(label)
    .when(on, (el) => el.bg(t.solid).text_color(t.solid_foreground))
    .when(!on && state !== "disabled", (el) => el.hover((s) => s.bg(t.hover)))
    .child(svg(`mods/${from}/${icon}.svg`).size(18).flex_none());
}

// The issues that have a page: none when no mod shows it.
export const knownIssues = () => (pages().some(({ name }) => name === "Issue") ? work().issues : []);

function openIssue({ id, issue }) {
  run("page.open", { name: "Issue", title: issue, props: { item: id } });
}

// Opens the Inbox at an item, such as a thread, with the field for the reason ready when `refuse` is set.
export function openThread(thread, { refuse = false } = {}) {
  // The Inbox follows each new `at`, so asking for the same thread again works too.
  const at = (shared("inbox.open")?.at ?? 0) + 1;
  setShared("inbox.open", { thread, refuse, at });
  run("page.open", { name: "Inbox" });
}

// Opens the page of an issue that egregore lists, and any other address on the web.
export function openLink(url, cx) {
  const issue = knownIssues().find((issue) => issue.url === url);
  if (issue) openIssue(issue);
  else cx.open_url(url);
}

const asLink = (element, text) => element.flex_none().cursor_pointer().underline().child(text);

export const forgeLink = (id, url, text) => asLink(Link.new(id).href(url), text);

// A link to an issue that egregore lists opens its page. Any other one opens the forge.
export function issueLink(id, key, url, page) {
  if (!url) return div().flex_none().child(key);
  const issue = page.known.get(url);
  return issue ? asLink(Button.new(id).on_click(() => openIssue(issue)), key) : forgeLink(id, url, key);
}

// Text whose issue numbers have links. Only that text needs its own handler for a click on a link.
function linkedMarkdown(id, text) {
  return TextView.markdown(id, text).raw_html(false).on_link_click(openLink);
}

function textView(id, text, isLinked) {
  const view = isLinked ? linkedMarkdown(id, text) : TextView.markdown(id, text).raw_html(false);
  return view.selectable(true);
}

export function markdown(id, text, pages) {
  const linked = linkIssues(text, pages);
  return textView(id, linked, linked !== text);
}

// What was said on a thread. Only the operator's replies reach the agents they name, so no other one is marked.
function said(t, id, role, text, { pages }, names) {
  if (role !== "operator") return markdown(id, text, pages);
  const linked = linkIssues(text, pages);
  const marked = markMentions(linked, names);
  return marked.ranges.reduce((view, { start, end }) => view.highlight_range(start, end, t.selection),
    textView(id, marked.text, linked !== text));
}

export const copy = ({ textSize }, ...children) => v_flex().w_full().max_w(COPY_WIDTH).mt(14).gap(10).text_size(textSize).children(children);

// The text as a paragraph, or nothing when there is none.
const prose = (id, text, item) => (text ? [copy(item, markdown(id, text, item.pages))] : []);

// Who an item is from and what it is about, with its buttons. `links` are to what it is about. An item without `dismiss`
// has that button elsewhere.
export function header(t, { id, role, project, links, age, pinned, pin, remind = [], dismiss }, page) {
  return h_flex().items_center().gap(6)
    .child(h_flex().flex_1().min_w(0).flex_wrap().items_center().gap(12).text_size(14).text_color(t.muted)
      .child(h_flex().flex_none().items_center().gap(7).child(authorMark(t, role)).child(nameOf(role)))
      .when(Boolean(links), (el) => el.child(links).child(project.split("/").at(-1)))
      .when(Boolean(age), (el) => el.child(age)))
    .child(iconButton(t, `pin-${id}`, { icon: "pin", label: pinned ? "Unpin" : "Pin", on: pinned, state: page.state }, pin))
    .children(remind)
    .when(Boolean(dismiss), (el) =>
      el.child(iconButton(t, `dismiss-${id}`, { icon: "dismiss", label: "Dismiss", state: page.state }, dismiss)));
}

function threadHeader(t, { thread, subject, pages, asks }, page) {
  return header(t, {
    id: thread.id, role: thread.author_role, pinned: thread.pinned, project: subject?.project,
    links: subject && issueLink(`from-${thread.id}`, subject.issue, pages.get(subject.issue), page),
    age: ageOf(thread.last_activity_at, page.now), pin: (cx) => page.pin(thread, cx),
    remind: [page.remindButton(t, thread)], dismiss: asks ? (cx) => page.dismiss(thread, cx) : null,
  }, page);
}

export function title(id, text, pages, narrow) {
  const linked = linkTitle(text, pages);
  return div().w_full().mt(12).mb(4).text_size(narrow ? 28 : 34).line_height(1.08).font_semibold()
    .child(linked ? linkedMarkdown(`title-${id}`, linked) : text);
}

function runOf(t, { kind, lines }) {
  const fill = { "+": `${t.ansi2}20`, "-": `${t.ansi1}20` }[kind];
  return v_flex().min_w_full().px(12).whitespace_nowrap()
    .when(Boolean(fill), (el) => el.bg(fill))
    .when(!fill, (el) => el.text_color(t.muted))
    .children(lines.map((line) => div().child(line || " ")));
}

function fileDiff(t, id, { path, diff }) {
  const note = diffNote(diff);
  return v_flex().w_full().mt(14).bg(t.raised).font_family(monospace()).text_size(13)
    .child(div().px(12).py(8).border_b(1).border_color(t.border).child(path))
    .child(note
      ? div().px(12).py(8).text_color(t.muted).child(note)
      : h_flex().id(id).w_full().py(8).line_height(1.55).overflow_x_scrollbar().mode("hover")
        .child(v_flex().flex_none().min_w_full().children(diffRuns(diff).map((run) => runOf(t, run)))));
}

function askedOf(t, attachment, item) {
  const id = attachment.id;
  switch (attachment.kind) {
    case "file_request":
      return attachment.files.flatMap((file, index) => [
        ...prose(`reason-${id}-${index}`, file.reason, item),
        fileDiff(t, `diff-${id}-${index}`, file),
      ]);
    case "spec_draft":
      return [copy(item, attachment.text === null ? "No spec is stored for this draft." : markdown(`spec-${id}`, attachment.text, item.pages))];
    case "poll":
      return [...prose(`question-${id}`, attachment.question, item), ...prose(`why-${id}`, attachment.why_now, item)];
    default:
      return [...prose(`note-${id}`, attachment.text, item), ...prose(`context-${id}`, attachment.context, item)];
  }
}

// What marks an answer or a reply until its undo time ends.
function waits(t, row, page, name = []) {
  return h_flex().gap(8).items_center().children(name)
    .child(div().text_color(t.muted).child("waits"))
    .child(textButton(t, `undo-${row.id}`, { label: "Undo", state: page.state }, (cx) => page.undo(row, cx)));
}

export function answerButtons(t, place, attachment, page, thread, fill) {
  return choicesOf(attachment).map((choice, index) =>
    textButton(t, `${place}-${attachment.id}-${index}`, { ...choice, fill, state: page.state },
      (cx) => page.answer(thread, attachment, choice, cx)));
}

export function dismissButton(t, place, page, thread, fill) {
  return textButton(t, `${place}-dismiss-${thread.id}`, { label: "Dismiss", fill, state: page.state }, (cx) => page.dismiss(thread, cx));
}

const APPROVE = { id: "approve", label: "Approve", press: (page, work, cx) => page.approveWork(work, cx) };
const SEND_BACK = { id: "send-back", label: "Send back", press: (page, work, cx) => page.sendBackWork(work, cx) };
const START_ANYWAY = { id: "start", label: "Start anyway", press: (page, work, cx) => page.startWork(work, cx) };
const REMOVE = { id: "remove", label: "Remove", press: (page, work, cx) => page.removeWork(work, cx) };

const OPEN = { id: "open", label: "Open issue", press: (page, work, cx) => page.openWork(work, cx), needsNoDaemon: true };

// The answers to a pull request or an issue that is no thread, the main one first. An issue without its id is from a
// daemon that starts none here, so its web page takes the answer.
export function answersOf(work) {
  if (work.kind === "held_pull_request") return [APPROVE, SEND_BACK];
  if (work.issue) return [START_ANYWAY, REMOVE];
  return work.url ? [OPEN] : [];
}

export function workButtons(t, place, work, page, fill) {
  return answersOf(work).map(({ id, label, press, needsNoDaemon }, at) =>
    textButton(t, `${place}-${id}-${work.id}`, { label, main: at === 0, fill, state: needsNoDaemon ? "enabled" : page.state },
      (cx) => press(page, work, cx)));
}

function changed(t, size) {
  const { added, removed } = sizeText(size);
  return h_flex().gap(12).font_family(monospace()).text_size(20).font_semibold()
    .child(div().text_color(t.ansi2).child(added))
    .child(div().text_color(t.red_text).child(removed));
}

// Why a pull request or an issue that is no thread waits, what triage said about it, and how large it is.
export function workBody(t, item) {
  const { work, pages } = item;
  const { id, reasons, size } = work;
  return copy(item, workText(work)).id(`work-${id}`)
    .when(reasons.length > 0, (el) => el.child(
      div().id(`reasons-${id}`).child(markdown(`reasons-text-${id}`, reasonList(reasons), pages))))
    .when(Boolean(size), (el) => el.child(changed(t, size).id(`size-${id}`)));
}

const tail = (t) => h_flex().flex_none().ml_auto().text_color(t.muted).whitespace_nowrap();

// The key of a pull request or an issue that is no thread, and that of the issue that a pull request is for. `place` starts
// the ids of the links.
export function workLinks(t, place, { id, kind, key, url, issue }, page) {
  const closes = kind === "held_pull_request" ? page.issuesById.get(issue) : null;
  return h_flex().flex_none().gap(4).child(issueLink(`${place}-${id}`, key, url, page))
    .when(Boolean(closes), (el) => el.child("for").child(issueLink(`${place}-closes-${id}`, closes.issue, closes.url, page)));
}

export const workTail = (t, work, page) => tail(t).child(workLinks(t, "row-issue", work, page));

// The issue and the age of a thread, at the end of its row.
export function threadTail(t, { thread, subject, pages }, page) {
  return tail(t)
    .when(Boolean(subject), (el) => el.child(issueLink(`row-issue-${thread.id}`, subject.issue, pages.get(subject.issue), page)).child(", "))
    .child(ageOf(thread.last_activity_at, page.now));
}

function optionCards(t, attachment, page, thread) {
  const cards = choicesOf(attachment).map((choice, index) =>
    pressable(t, `card-${attachment.id}-${index}`, page.state, (cx) => page.answer(thread, attachment, choice, cx))
      .flex_1().flex_basis(260).max_w(420).px(12).py(10).bg(t.raised)
      .when(page.state !== "disabled", (el) => el.hover((s) => s.bg(t.hover)))
      .child(h_flex().w_full().items_start().justify_between().gap(8)
        .child(div().flex_1().min_w(0).font_semibold().child(choice.label))
        .when(choice.main, (el) => el.child(div().flex_none().text_size(13).text_color(t.muted).child("Recommended")))));
  return h_flex().w_full().flex_wrap().items_start().gap(8).mt(16).children(cards);
}

// What stands under an attachment: its verdict, the answer that waits, or the ways to answer it here.
function answerOf(t, attachment, item, page) {
  const { thread, open } = item;
  if (attachment.verdict) return [div().mt(16).text_color(t.muted).child(answerName({ action: attachment.verdict.verdict, choice: attachment.verdict.choice }))];
  const row = page.held.get(attachment.id);
  if (row) return [waits(t, row, page, [div().font_semibold().child(answerName(row))]).mt(16)];
  if (attachment.kind === "poll") return [optionCards(t, attachment, page, thread)];
  // With one question the bar holds its buttons.
  return open.length > 1 ? [h_flex().mt(16).gap(8).children(answerButtons(t, "here", attachment, page, thread))] : [];
}

function saying(t, role, body, tail = []) {
  return h_flex().w_full().items_start().gap(10)
    .child(div().flex_none().pt(6).child(authorMark(t, role)))
    .child(v_flex().flex_1().min_w(0).child(div().font_semibold().child(nameOf(role))).child(body).children(tail));
}

function talk(t, item, page) {
  const { info, replies } = item;
  if (!info.messages.length && !replies.length) return [];
  const onBoard = info.messages.map(({ id, author_role: role, body }) =>
    saying(t, role, said(t, `said-${id}`, role, body, item, page.picker.names)));
  const waiting = replies.map((row) => saying(t, "operator", said(t, `sent-${row.id}`, "operator", row.text, item, page.picker.names), [
    waits(t, row, page).mt(4),
  ]));
  return [v_flex().w_full().max_w(COPY_WIDTH).mt(16).gap(10).children([...onBoard, ...waiting])];
}

export const itemPage = (t, item, page) => [
  threadHeader(t, item, page),
  title(item.id, item.thread.title, item.pages, page.narrow),
  ...itemBody(t, item, page),
];

// What a thread says and asks, without its author and its title.
export function itemBody(t, item, page) {
  const { thread, info, error } = item;
  const asked = (wanted) => (info?.attachments ?? []).filter(wanted)
    .flatMap((attachment) => [...askedOf(t, attachment, item), ...answerOf(t, attachment, item, page)]);
  return [
    ...prose(`body-${thread.id}`, bodyOf(thread, info), item),
    ...(info || !error ? [] : [div().mt(16).text_color(t.red_text).child(error)]),
    ...asked((attachment) => attachment.kind !== "poll"),
    ...(info ? talk(t, item, page) : []),
    ...asked((attachment) => attachment.kind === "poll"),
  ];
}

function replyField(t, item, page) {
  const { field, refusing } = item;
  const box = h_flex().w_full().min_w(0).px(10).min_h(35).items_center().bg(t.raised)
    .when(page.state === "disabled", (el) => el.opacity(DISABLED))
    .when(Boolean(field), (el) => el.child(Input.new(refusing ? field.reason : field.reply).flex_1().min_w(0)));
  return h_flex().flex_1().min_w(200).gap(4).items_stretch()
    .child(page.picker.over(t, box, authorMark, field?.reply))
    .child(textButton(t, `send-${item.thread.id}`, { label: "Send", state: page.state }, (cx) => page.pressSend(item.thread.id, cx)));
}

// The bar below an item, which holds its answers.
export const barFrame = (t, page) =>
  h_flex().w_full().flex_none().gap(8).py(12).items_stretch().border_t(1).border_color(t.border).bg(t.background)
    .px(page.barPadding);

export const workBar = (t, { work }, page) => barFrame(t, page).min_h(60).children(workButtons(t, "bar", work, page));

export function answerBar(t, item, page) {
  const { thread, open, asks, refusing } = item;
  const inBar = open.length === 1 && open[0].kind !== "poll" && !refusing;
  return barFrame(t, page)
    .when(page.narrow, (el) => el.flex_wrap())
    .when(inBar, (el) => el.children(answerButtons(t, "bar", open[0], page, thread)))
    .when(!asks, (el) => el.child(dismissButton(t, "bar", page, thread)))
    .child(replyField(t, item, page));
}
