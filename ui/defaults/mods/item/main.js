// The page of one issue: its step, what waits for the operator, its spec, the agent's session, and what happened to it.
// The prop `item` is the issue's id in `work()`. `page.open` shows another issue in the same tab.
import { View, div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { inbox, setFloatClearance, Terminal, thread, workForOperator, workItem } from "egregore";
import { checking, nextCommand, props, theme } from "herdr";
import { AnsweringPage, minuteOf, zoomed } from "./answering.js";
import { Divider } from "./divider.js";
import { issueActs } from "./acts.js";
import { conditionList, conditionMark, markOf, stepBar } from "./drawing.js";
import { historyOf } from "./history.js";
import { answerBar, COPY_WIDTH, forgeLink, itemBody, markdown, monospace, pressable, workBar, workBody } from "./item.js";
import { ageOf } from "./items.js";
import { Menu } from "./menus.js";
import {
  agentOf, answerableWork, approverOf, capitalized, conditionText, firstCondition, holdOf, lastAgentOf,
  needsOf, pickMark, placeOf, specAndQuestions, viewShown, viewsOf,
} from "./work.js";
import { isWaitingForOperator } from "./waiting.js";

const TICK = 250;
const NARROW = 900;
const NARROW_SECTION = 0.8;
const PADDING = 32;
const STEP_BAR = { line: 6, gap: 4, padding: 5, textSize: 14 };
// The window and the undo bar leave 21 px below a float, and the page wants 10 above its answer bar.
const EXTRA_FLOAT_GAP = 11;
const APPROVED_BY = { operator: "Approved by you", aeon: "Approved by the aeon" };

const infoOf = (id) => thread(id).thread;

const pullRequestLink = (id, { url, number }) => forgeLink(id, url, `Pull request #${number}`);

class IssuePage extends AnsweringPage {
  constructor(cx) {
    super(cx);
    this.id = props()?.item ?? "";
    this.item = null;
    this.items = [];
    this.picked = null;
    this.shown = null;
    this.lastAsked = null;
    this.width = 0;
    this.height = 0;
    this.barHeight = 0;
    this.historyDivider = new Divider("history", "right", { rest: 420 });
    this.sectionDivider = new Divider("section", "top", { rest: 60 });
    this.work = null;
    this.menu = new Menu(cx, () => this.handle.focus());
    if (checking()) return;
    cx.timer.every(TICK, (cx) => {
      this.afterDraw(cx);
      if (minuteOf(Date.now()) !== minuteOf(this.now)) cx.notify();
    });
    cx.spawn(async () => {
      for (;;) if (await nextCommand() === "focus") this.takeKeyboard();
    });
  }

  // The terminal of the session takes the keyboard with a click, which also gives the page's pane the focus.
  takeKeyboard() {
    if (this.shown !== "session") this.handle.focus();
  }

  // ---------- What there is ----------

  read() {
    const listed = inbox();
    const read = workItem(this.id);
    this.threads = listed.threads;
    this.failure = listed.error ?? read.error;
    this.keep(read);
    this.ready = listed.running && read.running;
    this.unlisted = this.ready && !this.item;
    this.readAnswers(this.now);
    if (this.item) this.readNeeds();
    this.listNames(this.item && this.asked);
  }

  // Keeps the last state of an issue that is no longer listed, without what only a listed one has.
  keep({ item, running, error }) {
    if (item) {
      const merged = item.step === "merged" ? this.item?.pull_request : null;
      this.item = { ...item, pull_request: item.pull_request ?? merged ?? null };
    } else if (this.item && running && !error) {
      this.item = { ...this.item, conditions: [], agents: [], actions: [] };
    }
  }

  // The thread whose field the operator types in. It stays on screen whatever comes first meanwhile.
  get typedIn() {
    return this.refusing?.thread ?? (this.isTyping ? this.typing : null);
  }

  readNeeds() {
    const needs = needsOf(this.item, this.threads, this.held, infoOf);
    this.items = needs.map((listed) => this.itemOf(listed));
    this.followQuestions(this.now);
    this.needs = specAndQuestions(this.items, this.typedIn);
    this.mark = pickMark(this.item, needs);
    this.work = answerableWork(workForOperator().work, this.id);
    this.views = viewsOf(this.item, this.needs, this.work);
    if (!this.typedIn || this.asked?.thread.id !== this.typedIn) this.shown = viewShown(this.views, this.item.step, this.picked, this.mark);
    this.followAsked();
  }

  // Pauses the answers when another thread takes the place of the one on screen, unless the operator changed the tab.
  followAsked() {
    const asked = this.asked?.thread.id ?? null;
    if (this.lastAsked && asked !== this.lastAsked) this.pauseAnswers(this.now);
    this.lastAsked = asked;
  }

  // The thread that the shown view answers.
  get asked() {
    const { spec, questions: [question] } = this.needs;
    return { spec, question }[this.shown] ?? null;
  }

  pick(view, cx) {
    this.picked = { view, mark: this.mark };
    this.refusing = null;
    this.lastAsked = null;
    this.handle.focus();
    cx.notify();
  }

  // ---------- What follows a draw, or time ----------

  afterDraw(cx) {
    const asked = this.item && this.asked;
    if (asked) this.fieldOf(asked.thread.id, cx);
    if (this.refusing && this.refusing.thread !== asked?.thread.id) this.refusing = null;
    this.releaseFields();
    this.clearFloats(asked);
  }

  clearFloats(asked) {
    if (this.narrow) return setFloatClearance(null);
    setFloatClearance({ right: this.historyWidth, bottom: asked || this.shown === "work" ? Math.max(0, this.barHeight - EXTRA_FLOAT_GAP) : 0 });
  }

  // ---------- Drawing ----------

  get narrow() {
    return this.width > 0 && this.width <= NARROW;
  }

  get historyWidth() {
    return this.historyDivider.size(Math.max(300, Math.round(this.width / 2.7)), this.width);
  }

  get barPadding() {
    return PADDING;
  }

  about(t) {
    const { issue, url, project, pull_request, conditions } = this.item;
    const first = firstCondition(conditions);
    const name = project.split("/").at(-1);
    return h_flex().w_full().min_h(28).flex_wrap().items_center().gap(12).text_size(14).text_color(t.muted)
      .when(Boolean(first), (el) => el.child(h_flex().id("item-condition").min_w(0).items_center().gap(7)
        .children(conditionMark(t, first))
        .child(div().min_w(0).when(isWaitingForOperator(first), (el) => el.text_color(t.red_text)).child(conditionText(first)))))
      .child(url ? forgeLink("item-issue", url, `Issue ${issue}`) : div().child(`Issue ${issue}`))
      .when(Boolean(pull_request), (el) => el.child(pullRequestLink("item-pull-request", pull_request)))
      .when(name !== "egregore", (el) => el.child(name))
      .child(issueActs(t, "item", this.item, this).text_color(t.foreground));
  }

  tabs(t) {
    return h_flex().id("item-tabs").w_full().mt(18).gap(2).border_b(2).border_color(t.solid).children(this.views.map(({ id, name, waits }) => {
      const shown = id === this.shown;
      return pressable(t, `item-tab-${id}`, "enabled", (cx) => this.pick(id, cx))
        .px(12).py(5).flex().items_center().gap(8).whitespace_nowrap()
        .when(shown, (el) => el.bg(t.solid).text_color(t.solid_foreground))
        .when(!shown, (el) => el.hover((s) => s.bg(t.hover)))
        .when(waits, (el) => el.child(markOf(t, "operator")))
        .child(name);
    }));
  }

  head(t) {
    return v_flex().w_full().flex_none().px(PADDING).pt(22)
      .child(this.about(t))
      .child(div().id("item-title").w_full().mt(8).text_size(this.narrow ? 26 : 30).line_height(1.1).font_semibold().child(this.item.title ?? this.item.issue))
      .child(stepBar(t, "item", this.item.step, STEP_BAR).mt(20))
      .when(this.item.conditions.length > 1, (el) => el.child(conditionList(t, "item", this.item.conditions, { textSize: 15 }).mt(14)))
      .when(this.views.length > 0, (el) => el.child(this.tabs(t)));
  }

  // A view of text, which scrolls by itself unless the whole page does.
  text(key, children) {
    const content = v_flex().w_full().px(PADDING).pt(20).pb(36).children(children);
    if (this.narrow) return div().w_full().flex_1().child(content);
    return div().w_full().flex_1().min_h(0).child(v_flex().id(`item-text-${key}`).size_full().overflow_y_scrollbar().mode("hover").child(content));
  }

  quiet(t, text) {
    return this.text("quiet", [div().text_color(t.muted).child(text)]);
  }

  question(t) {
    const { thread } = this.asked;
    const titled = thread.title !== this.item.title;
    return this.text(thread.id, [
      ...(titled ? [div().w_full().text_size(24).line_height(1.15).font_semibold().child(thread.title)] : []),
      v_flex().w_full().when(!titled, (el) => el.mt(-14)).children(itemBody(t, this.asked, this)),
    ]);
  }

  review() {
    const { pull_request } = this.item;
    return this.text("review", [v_flex().id("item-review").w_full().max_w(COPY_WIDTH).gap(10).items_start()
      .child(capitalized(holdOf(this.item).reason))
      .when(Boolean(pull_request), (el) => el.child(pullRequestLink("item-review-link", pull_request)))]);
  }

  workView(t) {
    return this.text("work", [div().w_full().mt(-14).child(workBody(t, this.workItemOf(this.work)))]);
  }

  approval(t) {
    const approver = approverOf(this.item);
    return approver ? [markOf(t, approver), APPROVED_BY[approver]] : [];
  }

  spec(t) {
    const { spec } = this.item;
    const asked = this.asked;
    const about = [...(asked ? [] : this.approval(t)), ...(spec ? [`Revision ${spec.revision}`, ageOf(spec.created_at, this.now)] : [])];
    const pages = this.pages.get(this.item.project) ?? new Map();
    return this.text(`spec-${asked?.thread.id ?? ""}`, [
      h_flex().id("item-revision").w_full().items_center().gap(8).text_size(14).text_color(t.muted).children(about),
      ...(asked ? itemBody(t, asked, this) : [div().id("item-spec").w_full().max_w(COPY_WIDTH).mt(14).text_size(16).child(markdown("item-spec-text", spec.text, pages))]),
    ]);
  }

  session(t) {
    const agent = agentOf(this.item);
    const name = agent?.name ?? lastAgentOf(this.item.history);
    if (!name) return this.quiet(t, "No agent has started on this issue.");
    const about = h_flex().w_full().flex_none().gap(8).font_family(monospace()).text_size(14)
      .child(div().font_semibold().child(name))
      .when(Boolean(agent?.model), (el) => el.child(div().text_color(t.muted).child(agent.model)));
    return v_flex().id("item-session").w_full().flex_1().min_h(0).px(PADDING).py(18).gap(14).child(about)
      .child(agent
        ? div().w_full().flex_1().min_h(0).child(Terminal.new("session", { terminal: agent.terminal }))
        : div().text_color(t.muted).child("This agent has finished."));
  }

  view(t) {
    switch (this.shown) {
      case "question": return this.question(t);
      case "review": return this.review();
      case "work": return this.workView(t);
      case "spec": return this.spec(t);
      case "session": return this.session(t);
      default: return this.quiet(t, "No agent has started on this issue.");
    }
  }

  // The bar with the answers to what the shown view asks, if it asks anything.
  bar(t) {
    const bar = this.asked ? answerBar(t, this.asked, this) : this.shown === "work" ? workBar(t, { work: this.work }, this) : null;
    if (!bar) return [];
    return [div().id("item-answer").w_full().flex_none()
      .on_size_change(({ height }) => { this.barHeight = zoomed(height); })
      .child(bar)];
  }

  section(t) {
    const height = this.sectionDivider.size(this.height * NARROW_SECTION, this.height);
    return v_flex().relative().min_w(0)
      .when(!this.narrow, (el) => el.flex_1().h_full())
      .when(this.narrow, (el) => (this.shown === "session" ? el.h(height) : el.min_h(height)).w_full().flex_none())
      .child(this.head(t))
      .child(this.view(t))
      .children(this.bar(t))
      // Only a session has the height that the divider gives. The other views are as high as what they say.
      .when(this.narrow && this.shown === "session", (el) => el.child(this.sectionDivider.draw()));
  }

  entry(t, { who, sentence, at }) {
    return h_flex().w_full().items_start().gap(12).py(6).line_height(1.35)
      .child(div().flex_none().pt(5).child(markOf(t, who)))
      .child(div().flex_1().min_w(0).child(sentence))
      .child(div().flex_none().text_size(14).text_color(t.muted).child(ageOf(at, this.now)));
  }

  visit(t, { name, took, entries }, at) {
    const rows = entries.map((entry) => this.entry(t, entry));
    if (!name) return rows;
    const heading = h_flex().w_full().justify_between().gap(12).mt(18).mb(4).pt(5).border_t(5)
      .border_color(at === 0 ? t.yellow : t.solid)
      .child(div().font_semibold().child(name))
      .child(div().text_color(t.muted).child(ageOf(0, took)));
    return [heading, ...rows];
  }

  history(t) {
    return v_flex().w_full().px(20).pt(22).pb(30).text_size(15)
      .child(div().text_size(18).font_semibold().child("History"))
      .children(historyOf(this.item, this.now).flatMap((visit, at) => this.visit(t, visit, at)));
  }

  columns(t) {
    return h_flex().relative().w_full().flex_1().min_h(0).items_stretch()
      .child(this.section(t))
      .child(div().flex_none().w(this.historyWidth).h_full().border_l(1).border_color(t.border)
        .child(v_flex().id("item-history").size_full().overflow_y_scrollbar().mode("hover").child(this.history(t))))
      .child(this.historyDivider.draw());
  }

  column(t) {
    return div().w_full().flex_1().min_h(0).child(v_flex().id("item-column").size_full().overflow_y_scrollbar().mode("hover")
      .child(this.section(t))
      .child(div().w_full().flex_none().border_t(2).border_color(t.solid).child(this.history(t))));
  }

  content(t) {
    if (this.item) return [this.narrow ? this.column(t) : this.columns(t)];
    return this.unlisted ? [this.quiet(t, "egregore does not list this issue.")] : [];
  }

  render(cx) {
    this.now = Date.now();
    this.read();
    this.followDraw(cx);
    const t = theme();
    return v_flex().id("item").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4)
      .track_focus(this.handle)
      .on_key_down((event, cx) => {
        if (!this.isTyping || this.keyInNames(event, cx) || event.key !== "escape") return;
        cx.stop_propagation();
        this.leaveField(cx);
      })
      .on_scroll_wheel((_event, cx) => this.closeNames(cx))
      .on_size_change(({ width, height }, cx) => {
        this.width = zoomed(width);
        this.height = zoomed(height);
        cx.notify();
      })
      .when(Boolean(this.failure), (el) => el.child(this.errorBar(t, "item-error")))
      .children(this.content(t));
  }
}

export default class Issue extends View {
  init(_props, cx) {
    this.page = new IssuePage(cx);
  }

  render(cx) {
    return this.page.render(cx);
  }
}
