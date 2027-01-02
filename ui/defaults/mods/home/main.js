// The page a window opens on: the aeon's session, the queue, and the first item of the Inbox.
import { View, div } from "gpui-kit";
import { h_flex, Input, InputState, ScrollHandle, v_flex } from "gpui-base";
import { graph, inbox, setFloatClearance, Terminal, thread, work, workForOperator, workItem } from "egregore";
import { checking, nextCommand, run, terminals, theme } from "herdr";
import { AnsweringPage, minuteOf, zoomed } from "./answering.js";
import { Divider } from "./divider.js";
import { banner } from "./banner.js";
import { queueGraph } from "./blockers.js";
import { FilterPanel } from "./filter.js";
import { graphPage } from "./graph.js";
import { answerButtons, authorMark, markdown, openThread, pressable, threadTail, workButtons, workTail } from "./item.js";
import { bodyOf, listedThreads, listedWork, openCount, placeWork, workText } from "./items.js";
import { keyWriter, projectNames } from "./keys.js";
import { choice, iconButton, Menu, viewPanel } from "./menus.js";
import {
  emptyText, firstParagraph, inQueue, listedIssues, needsOperator, SORTS, TABS, viewFrom,
} from "./queue.js";
import { queueRow } from "./rows.js";
import { needsOf } from "./work.js";

const TICK = 250;
// The page is as wide as the window of the prototype without its sidebar of 252 px.
const MEDIUM = 928;
const NARROW = 608;
const WIDE_DESK = 410;
const DESK = 370;
const AEON_HEIGHT = 540;
// The undo bar stands this far above the prompt of the aeon's harness.
const ABOVE_PROMPT = 55;
const FIRST_TEXT = { size: 14.5, line: 1.4, lines: 4 };
// The muted color as a share of the text color. A `TextView` does not take the color of its container.
const MUTED = 0.65;

const infoOf = (id) => thread(id).thread;

class HomePage extends AnsweringPage {
  constructor(cx) {
    super(cx);
    this.queue = viewFrom(localStorage.getItem("queue"));
    this.openRow = null;
    this.revealing = null;
    // The panel that is open: "filter", "view", or null.
    this.panel = null;
    this.showsGraph = false;
    this.traced = null;
    this.issues = [];
    this.isRead = false;
    this.items = [];
    // An open row answers an item that the operator dismissed too, which `work` leaves out.
    this.answerable = [];
    this.work = [];
    this.lastAsked = null;
    this.width = 0;
    this.height = 0;
    // How high the first item of the Inbox is.
    this.firstHeight = 0;
    this.deskDivider = new Divider("desk", "right", { least: 260, rest: 300 });
    this.firstDivider = new Divider("first", "bottom", { least: 120, rest: 260 });
    this.aeonDivider = new Divider("aeon", "top", { rest: 60 });
    this.scroll = ScrollHandle.new();
    this.menu = new Menu(cx, () => this.handle.focus());
    this.filter = new FilterPanel(this, cx);
    if (checking()) return;
    this.find = InputState.new({ placeholder: "Find", value: this.queue.find });
    this.find.on("change", (_event, cx) => this.look({ find: this.find.value() }, cx));
    this.find.on("focus", () => { this.isFinding = true; });
    this.find.on("blur", () => { this.isFinding = false; });
    cx.timer.every(TICK, (cx) => {
      this.clearFloats();
      if (minuteOf(Date.now()) !== minuteOf(this.now)) cx.notify();
    });
    cx.spawn(async () => {
      for (;;) if (await nextCommand() === "focus") this.handle.focus();
    });
  }

  // The Inbox has the field for the reason.
  askReason(listed) {
    openThread(listed.id, { refuse: true });
  }

  // ---------- What there is ----------

  read() {
    const listed = inbox();
    const queue = work();
    this.threads = listed.threads;
    this.answerable = workForOperator().work;
    this.work = listedWork(this.answerable);
    this.issues = queue.issues;
    this.isRead = this.isRead || (queue.running && !queue.error);
    // The operator can answer the board while the queue cannot be read.
    this.failure = listed.error;
    this.queueFailure = queue.error;
    this.isRunning = queue.running;
    this.ready = listed.running && queue.running;
    this.readAnswers(this.now);
    this.names = projectNames(this.issues.filter(inQueue));
    this.keyOf = keyWriter(this.names);
    this.readFirst();
  }

  readFirst() {
    const placed = placeWork(listedThreads(this.threads, this.held), this.work);
    const first = placed.find(({ thread, work }) => work || openCount(thread, this.held) > 0);
    this.items = first ? [first.work ? this.workItemOf(first.work) : this.itemOf(first.thread)] : [];
    this.followAsked(first?.work?.id ?? this.items[0]?.open[0]?.id ?? null);
  }

  // Pauses the answers when their buttons appear or change. They take the place of queue rows, so a press may be meant
  // for a row.
  followAsked(asked) {
    if (asked && asked !== this.lastAsked) this.pauseAnswers(this.now);
    this.lastAsked = asked;
  }

  // The item of the Inbox that waits for the operator on this issue: the first thread, or else the issue itself or its
  // pull request.
  askingFor(issue) {
    const { item } = needsOperator(issue) ? workItem(issue.id) : { item: null };
    const [thread] = item ? needsOf(item, this.threads, this.held, infoOf) : [];
    return thread ?? this.work.find((work) => work.issue === issue.id) ?? null;
  }

  // The running aeon of this computer. The address of a terminal on another machine starts with the machine.
  get aeon() {
    return terminals().find(({ address, state, labels }) =>
      labels?.["egregore.role"] === "aeon" && state === "live" && !address.includes("/"))?.address ?? null;
  }

  // ---------- Changing what the queue shows ----------

  // Changes the view of the queue, and remembers it.
  look(change, cx) {
    this.queue = { ...this.queue, ...change };
    localStorage.setItem("queue", JSON.stringify(this.queue));
    cx?.notify();
  }

  // Changes the view with a press, which leaves the keyboard with the page.
  pressLook(change, cx) {
    this.handle.focus();
    this.look(change, cx);
  }

  toggleRow(id, cx) {
    this.handle.focus();
    this.openRow = this.openRow === id ? null : id;
    cx.notify();
  }

  togglePanel(panel, cx) {
    this.handle.focus();
    this.filter.press(() => {
      this.panel = this.panel === panel ? null : panel;
    }, cx);
  }

  // Shows a panel that another part of the window asked for. The graph takes the place of the queue and its panels.
  showPanel(panel) {
    this.panel = panel;
    this.showsGraph = false;
    this.traced = null;
  }

  // ---------- The graph ----------

  showGraph(cx) {
    this.showsGraph = true;
    this.handle.focus();
    cx.notify();
  }

  showQueue(cx) {
    this.showsGraph = false;
    this.traced = null;
    this.handle.focus();
    cx.notify();
  }

  // Shows an issue in the queue, whatever the queue showed before.
  showRow(issue, cx) {
    this.find.set_value("");
    this.look({ tab: "all", find: "" });
    this.openRow = issue.id;
    this.revealing = issue.id;
    this.showQueue(cx);
  }

  follow({ state, issue, url }, cx) {
    if (state === "queued") this.showRow(issue, cx);
    else if (url) cx.open_url(url);
  }

  trace(id, isOver, cx) {
    if (!isOver && this.traced !== id) return;
    this.traced = isOver ? id : null;
    cx.notify();
  }

  readGraphs() {
    const projects = [...new Set(this.issues.filter(inQueue).map(({ project }) => project))];
    const read = projects.map((project) => ({ ...graph(project), name: this.names.get(project) }));
    return {
      graph: queueGraph(this.issues, read.map(({ graph }) => graph).filter(Boolean)),
      unread: read.filter(({ graph }) => !graph),
    };
  }

  // ---------- Drawing ----------

  get narrow() {
    return this.width > 0 && this.width <= NARROW;
  }

  get deskWidth() {
    return this.deskDivider.size(this.width > MEDIUM ? WIDE_DESK : DESK, this.width);
  }

  get barPadding() {
    return 14;
  }

  clearFloats() {
    setFloatClearance(this.narrow || this.showsGraph ? null : { right: this.deskWidth, bottom: ABOVE_PROMPT });
  }

  session(t) {
    const { aeon } = this;
    return div().id("home-aeon").w_full().flex_1().min_h(0).px(16).py(14)
      .child(aeon
        ? Terminal.new("aeon", { terminal: aeon })
        : div().id("home-no-aeon").text_color(t.muted).child(this.isRunning
          ? "No aeon is running. `egregore daemon log` says why."
          : "No aeon is running, because the daemon is not. Run `egregore` to start both."));
  }

  head(t) {
    return h_flex().w_full().px(14).pb(10).items_center().gap(8)
      .child(div().flex_1().text_size(18).font_semibold().child("Queue"))
      .child(iconButton(t, "queue-add", { icon: "plus", label: "Add to queue" }, () => run("mod.open", { name: "add-issue" })))
      .child(iconButton(t, "queue-graph", { icon: "graph", label: "Graph" }, (cx) => this.showGraph(cx)));
  }

  controls(t) {
    const sorts = { id: "queue-sort", options: SORTS, picked: this.queue.sort, choose: (sort) => this.look({ sort }) };
    const sort = iconButton(t, sorts.id, { icon: "sort", label: "Sort" }, () => {});
    return h_flex().w_full().px(14).pb(10).items_stretch().gap(6)
      .child(h_flex().id("queue-find").flex_1().min_w(0).px(10).items_center().bg(t.raised)
        .when(Boolean(this.find), (el) => el.child(Input.new(this.find).w_full().min_w(0).accessibility_label("Find in queue"))))
      .when(this.filter.projects.length > 0 || this.panel === "filter", (el) => el.child(this.panelButton(t, "filter", "Filter")))
      .child(this.menu.under(t, sort, sorts, "top_right"))
      .child(this.panelButton(t, "view", "View"));
  }

  panelButton(t, panel, label) {
    return iconButton(t, `queue-${panel}`, { icon: panel, label, isOn: this.panel === panel }, (cx) => this.togglePanel(panel, cx));
  }

  tabs(t) {
    return h_flex().id("queue-tabs").w_full().flex_none().px(14).pb(8).gap(2).overflow_x_scroll().children(TABS.map(({ id, name }) => {
      const isShown = id === this.queue.tab;
      return choice("tab", isShown, pressable(t, `queue-tab-${id}`, "enabled", (cx) => this.pressLook({ tab: id }, cx))
        .px(6).py(2).text_size(14).whitespace_nowrap()
        .when(isShown, (el) => el.bg(t.solid).text_color(t.solid_foreground))
        .when(!isShown, (el) => el.hover((s) => s.bg(t.hover)))
        .child(name));
    }));
  }

  queueHead(t) {
    return v_flex().w_full().flex_none().pt(12).border_b(1).border_color(t.border)
      .child(this.head(t))
      .child(this.controls(t))
      .children(this.filter.draw())
      .when(this.panel === "view", (el) => el.child(viewPanel(t, this.queue, (part, cx) => this.pressLook({ [part]: !this.queue[part] }, cx))))
      .child(this.tabs(t));
  }

  // The rows of the queue. `before` is how many children stand above them in the part that scrolls.
  rows(t, before) {
    const shown = listedIssues(this.issues, this.queue);
    const at = shown.findIndex(({ id }) => id === this.revealing);
    if (at >= 0) this.scroll.scroll_to_item(before + at);
    this.revealing = null;
    if (shown.length) return shown.map((issue) => queueRow(t, issue, this));
    return this.isRead ? [div().id("queue-empty").px(14).py(22).text_color(t.muted).child(emptyText(this.queue))] : [];
  }

  // The first item of the Inbox. Its section goes when nothing waits for the operator, and the queue takes the space.
  first(t) {
    const [item] = this.items;
    if (!item) return [];
    const { id, thread, work, info, error, open: [attachment] } = item;
    const { title, author_role } = thread ?? work;
    const text = work ? workText(work) : firstParagraph(title, bodyOf(thread, info), attachment);
    const { size, line, lines } = FIRST_TEXT;
    const height = this.firstDivider.size(this.firstHeight, this.height);
    // In one column the section is as high as its content, because the whole page scrolls.
    const isSized = !this.narrow && this.firstDivider.isMoved;
    return [v_flex().id("home-first").w_full().flex_none().px(14).pt(12).pb(14).border_color(t.solid)
      .when(isSized, (el) => el.h(height))
      .on_size_change((size, cx) => {
        this.firstHeight = zoomed(size.height);
        cx.notify();
      })
      .when(!this.narrow, (el) => el.border_t(2))
      .when(this.narrow, (el) => el.border_b(2))
      .child(div().mb(8).text_size(18).font_semibold().child("Inbox"))
      .child(h_flex().w_full().items_start().gap(9)
        .when(isSized, (el) => el.flex_1().min_h(0).items_stretch())
        .child(div().flex_none().pt(6).child(authorMark(t, author_role)))
        .child(v_flex().flex_1().min_w(0)
          .child(pressable(t, `first-title-${id}`, "enabled", () => openThread(id)).w_full().m(-2)
            .text_size(16).line_height(1.3).font_semibold().hover((s) => s.underline())
            .child(div().w_full().child(title)))
          .when(Boolean(text), (el) => el.child(div().id("first-text").w_full().mt(4)
            .when(!isSized, (el) => el.max_h(size * line * lines).overflow_hidden())
            .when(isSized, (el) => el.flex_initial().min_h(0).overflow_y_scroll())
            .text_size(size).line_height(line).opacity(MUTED).child(markdown(`first-body-${id}`, text, item.pages))))
          .when(Boolean(error) && !info, (el) => el.child(div().id("first-error").mt(4).text_size(size).text_color(t.red_text).child(error)))
          .child(h_flex().w_full().mt(10).flex_wrap().items_center().gap(6)
            .when(Boolean(attachment), (el) => el.children(answerButtons(t, "first", attachment, this, thread)))
            .when(Boolean(work), (el) => el.children(workButtons(t, "first", work, this)))
            .child(work ? workTail(t, work, this) : threadTail(t, item, this)))))];
  }

  columns(t) {
    const first = this.first(t);
    return h_flex().relative().w_full().flex_1().min_h(0).items_stretch()
      .child(v_flex().flex_1().min_w(0).h_full()
        .child(div().id("home-banner").w_full().h(118).flex_none().accessibility_label("egregore").child(banner(t)))
        .child(this.session(t)))
      .child(v_flex().id("home-desk").relative().w(this.deskWidth).flex_none().h_full().border_l(2).border_color(t.solid)
        .child(this.queueHead(t))
        .child(div().id("queue-space").w_full().flex_1().min_h(0).child(v_flex().id("queue-list").size_full().overflow_y_scrollbar().mode("hover")
          .track_scroll(this.scroll).children(this.rows(t, 0))))
        .children(first.length ? [...first, this.firstDivider.draw()] : []))
      .child(this.deskDivider.draw());
  }

  // One column, which scrolls as a whole. The rows are its own children, so that it can scroll to one.
  column(t) {
    const above = [
      v_flex().relative().w_full().h(this.aeonDivider.size(AEON_HEIGHT, this.height)).flex_none().border_b(2).border_color(t.solid)
        .child(this.session(t)).child(this.aeonDivider.draw()),
      ...this.first(t),
      this.queueHead(t),
    ];
    return div().w_full().flex_1().min_h(0).child(v_flex().id("home-column").size_full().overflow_y_scrollbar().mode("hover")
      .track_scroll(this.scroll).children([...above, ...this.rows(t, above.length)]));
  }

  content(t) {
    if (this.showsGraph) return div().w_full().flex_1().min_h(0).child(graphPage(t, this.readGraphs(), this));
    return this.narrow ? this.column(t) : this.columns(t);
  }

  key(event, cx) {
    if (event.key === "tab") this.filter.steer("keyboard", cx);
    if (event.key !== "escape" || !this.isFinding) return;
    cx.stop_propagation();
    this.handle.focus();
  }

  render(cx) {
    this.now = Date.now();
    this.read();
    this.filter.read();
    const t = theme();
    const failure = this.failure ?? this.queueFailure;
    return v_flex().id("home").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4)
      .track_focus(this.handle)
      .on_key_down((event, cx) => this.key(event, cx))
      .on_mouse_down("left", (_event, cx) => this.filter.steer("mouse", cx))
      .on_size_change(({ width, height }, cx) => {
        this.width = zoomed(width);
        this.height = zoomed(height);
        cx.notify();
      })
      .when(Boolean(failure), (el) => el.child(this.errorBar(t, "home-error", failure)))
      .child(this.content(t));
  }
}

export default class Home extends View {
  init(_props, cx) {
    this.page = new HomePage(cx);
  }

  render(cx) {
    return this.page.render(cx);
  }
}
