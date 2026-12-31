// The Inbox page: the ranked threads of egregore's board, held pull requests, and under-specified issues one at a time,
// a list of them beside, and the merged pull requests after the last one. A second copy with the prop `part: "count"`
// counts what waits for the operator.
import { View, div } from "gpui-kit";
import { h_flex, ScrollHandle, v_flex } from "gpui-base";
import {
  inbox, mergedPullRequests, react, reactToWork, recordEngagement, remind, removeReaction, removeReminder,
  removeWorkReaction, setFloatClearance, setPageCount, waitingAnswers, workForOperator,
} from "egregore";
import { checking, focused, nextCommand, panes, props, shared, theme, window } from "herdr";
import { AnsweringPage, LISTED_WITHIN, minuteOf, zoomed } from "./answering.js";
import { Engagement } from "./engagement.js";
import { historyPage } from "./history.js";
import { answerBar, answersOf, itemPage, workBar } from "./item.js";
import {
  choicesOf, countOf, hasChanged, holdAnswers, keptMerged, listedThreads, listedWork, newestUndo, placeWork,
  remindedThreads, replacementOf,
} from "./items.js";
import { listRows } from "./list.js";
import { RemindMenu, remindButton, reminderSection } from "./remind.js";
import { workPage } from "./work.js";

// A clone's path has the clone's name.
const MOD = "mods/inbox/".split("/")[1];
const HISTORY = "history";
// Where the `undo` mod tells which thread it took a reminder off.
const REMINDER_UNDONE = "inbox.reminder_undone";
const GESTURE_ENDS = 150;
const TICK = 250;
const MERGED_ROWS = 14;
const NARROW = 900;
const LIST_HEIGHT = 230;
const ONE_ROW_BAR = 60;
// The window and the undo bar leave 21 px below a float, and the page wants 10 above its answer bar.
const EXTRA_FLOAT_GAP = 11;

class PageCount {
  constructor() {
    this.held = new Map();
    this.before = new Map();
  }

  render() {
    const { threads } = inbox();
    const onBoard = (row) => hasChanged(this.before.get(row.attachment) ?? { id: row.thread }, threads);
    const { answers } = waitingAnswers();
    this.held = holdAnswers(this.held, answers, Date.now(), onBoard);
    // Keep the first listing: a read can list the answer as waiting when its thread already has the verdict.
    this.before = new Map([...this.held].flatMap(([attachment, { thread }]) => {
      const listed = this.before.get(attachment) ?? threads.find(({ id }) => id === thread);
      return listed ? [[attachment, listed]] : [];
    }));
    setPageCount(countOf(threads, this.held, workForOperator().work) || null);
    return div();
  }

  close() {}
}

class InboxPage extends AnsweringPage {
  constructor(cx) {
    super(cx);
    this.itemScroll = ScrollHandle.new();
    this.listScroll = ScrollHandle.new();
    this.engagement = new Engagement((events) => {
      // Events the daemon does not take are dropped: they only tune the ranking.
      if (!this.failure) recordEngagement(events).catch(() => {});
    });
    this.menu = null;
    this.remindFocus = cx.focus_handle();
    this.overRemindButton = false;
    // When the undo bar last took back a reminder. It is kept across restarts, so an earlier one counts as seen.
    this.undoneAt = shared(REMINDER_UNDONE)?.at ?? 0;
    // The thread that becomes the item once it is listed again.
    this.returning = null;
    this.order = [];
    // The item that another page asked for, until the page shows it.
    this.opening = null;
    this.work = [];
    this.merged = [];
    this.current = null;
    this.mergedCount = MERGED_ROWS;
    this.width = 0;
    this.barHeight = ONE_ROW_BAR;
    this.wheelAt = 0;
    // The top of the mark that a scroll reveals, in the item's content.
    this.markTop = 0;
    if (checking()) return;
    cx.timer.every(TICK, (cx) => {
      this.afterDraw(cx);
      this.readMoreMerged(cx);
      if (minuteOf(Date.now()) !== minuteOf(this.now)) cx.notify();
    });
    this.listen(cx);
  }

  listen(cx) {
    cx.spawn(async () => {
      for (;;) if (await nextCommand() === "focus") {
        this.closeMenu();
        this.handle.focus();
      }
    });
  }

  close() {
    this.engagement.send(Date.now());
  }

  opened(listed) {
    this.engagement.open(listed);
  }

  did(thread, kind) {
    this.engagement.did(thread, kind);
  }

  reveal(listed, cx) {
    if (this.current !== listed.id) this.choose({ id: listed.id, thread: listed }, cx);
  }

  // ---------- What there is ----------

  read() {
    const now = Date.now();
    const listed = inbox();
    this.threads = listed.threads;
    this.failure = listed.error;
    // A failed read keeps what the last one listed. Only the board decides whether the page shows an error.
    this.work = workForOperator().work;
    this.ready = listed.running || listed.threads.length + this.work.length > 0;
    this.readAnswers(now);
    const placed = placeWork(listedThreads(this.threads, this.held), listedWork(this.work));
    this.reminded = remindedThreads(this.threads, this.held);
    this.follow(placed.map(({ id }) => id), now);
    this.followReminders(now);
    this.items = placed.map(({ thread, work }) => (thread ? this.itemOf(thread) : this.workItemOf(work)));
    this.followQuestions(now);
    this.followOpen();
    this.listNames(this.item?.thread && this.item);
    this.merged = keptMerged(this.merged, mergedPullRequests(this.mergedCount));
  }

  // Keeps the current item while the list changes around it.
  follow(ids, now) {
    if (this.order.some((id) => !ids.includes(id))) this.pauseAnswers(now);
    const wasEmpty = this.order.length === 0;
    if (this.current === HISTORY ? wasEmpty && ids.length > 0 : !ids.includes(this.current)) {
      this.show(replacementOf(this.current, this.order, ids) ?? ids[0] ?? HISTORY);
    }
    this.order = ids;
  }

  // Makes a thread the item when its reminder was undone, here or in the undo bar.
  followReminders(now) {
    const undone = shared(REMINDER_UNDONE);
    if (undone && undone.at !== this.undoneAt) {
      this.undoneAt = undone.at;
      this.expect(undone.thread);
    }
    if (!this.returning) return;
    const listed = this.order.includes(this.returning.thread);
    if (listed) {
      // An answer pressed now is meant for the item before.
      this.pauseAnswers(now);
      this.show(this.returning.thread);
    }
    if (listed || now >= this.returning.until) this.returning = null;
  }

  expect(thread) {
    this.returning = { thread, until: Date.now() + LISTED_WITHIN };
  }

  // Takes the thread that another page asked for, once for each time it asks.
  followOpen() {
    const open = shared("inbox.open");
    if (!open || !this.ready || String(open.at) === localStorage.getItem("opened")) return;
    localStorage.setItem("opened", String(open.at));
    this.opening = { thread: open.thread, refuse: open.refuse, isShown: false };
  }

  // Shows the thread that another page asked for, and its field for the reason once the attachment to refuse is read.
  showOpening(cx) {
    const { thread, refuse, isShown } = this.opening ?? {};
    const item = this.items?.find(({ id }) => id === thread);
    if (!item || (isShown && this.current !== thread)) {
      this.opening = null;
      return;
    }
    if (!isShown) {
      this.choose(item, cx);
      this.opening.isShown = true;
    }
    if (refuse && !item.info) return;
    this.opening = null;
    if (!refuse || !item.open.length) return;
    this.askReason(item.thread, item.open[0], cx);
    cx.notify();
  }

  show(id) {
    if (this.menu && this.menu.thread !== id) {
      this.closeMenu();
      // The next draw gives the page the keyboard of the closed menu.
      this.hasPane = false;
    }
    // The button of the item before goes without a hover event.
    if (this.current !== id) this.overRemindButton = false;
    if (this.refusing?.thread !== id) this.refusing = null;
    this.current = id;
    this.scrollTo(0);
    const row = this.order.indexOf(id);
    if (row >= 0) this.revealRow = true;
  }

  get item() {
    return this.items.find(({ id }) => id === this.current);
  }

  // ---------- Stepping and scrolling ----------

  scrollTo(top) {
    this.picker.close();
    this.markTop = Math.max(0, top);
    this.itemScroll.scroll_to_item(0);
  }

  scrollState() {
    const top = this.itemScroll.offset().y;
    const view = this.itemScroll.viewport_size().height;
    const left = this.itemScroll.content_size().height - top - view;
    return { top, view, left, atTop: top <= 1, atEnd: left <= 1 };
  }

  placeAfter(direction) {
    const places = [...this.order, HISTORY];
    return direction ? places[places.indexOf(this.current) + direction] : undefined;
  }

  step(direction, cx) {
    const next = this.placeAfter(direction);
    if (!next) return;
    this.engagement.step();
    this.show(next);
    cx.notify();
  }

  pageBy(direction, cx) {
    const { top, view, atTop, atEnd } = this.scrollState();
    if (direction > 0 ? atEnd : atTop) return this.step(direction, cx);
    const bottom = this.itemScroll.content_size().height - 1;
    this.scrollTo(direction > 0 ? Math.min(bottom, top + view * 1.9) : top - view * 0.9);
    cx.notify();
  }

  // Steps once in a gesture, and only when the item stood at that end as the gesture began.
  wheel(event, cx) {
    this.closeNames(cx);
    const now = Date.now();
    if (now - this.wheelAt >= GESTURE_ENDS) this.gesture = { ...this.scrollState(), stepped: false };
    this.wheelAt = now;
    if (this.gesture.stepped) return cx.stop_propagation();
    const direction = -Math.sign(event.delta.y);
    if (!this.placeAfter(direction) || !(direction > 0 ? this.gesture.atEnd : this.gesture.atTop)) return;
    this.gesture.stepped = true;
    cx.stop_propagation();
    this.step(direction, cx);
  }

  // ---------- Reminders ----------

  remindButton(t, listed) {
    return remindButton(t, listed, this);
  }

  toggleMenu(listed, cx) {
    if (this.menu) {
      this.closeMenu();
      return cx.notify();
    }
    this.press(cx, () => {
      this.picker.close();
      this.menu = new RemindMenu(listed.id, cx);
    });
  }

  closeMenu() {
    this.menu?.release();
    this.menu = null;
  }

  // The button closes the menu itself, with the click that this press begins.
  pressOutsideMenu(cx) {
    if (this.overRemindButton) return;
    this.closeMenu();
    this.handle.focus();
    cx.notify();
  }

  menuKey(event, cx) {
    const act = {
      down: () => this.menu.move(1),
      up: () => this.menu.move(-1),
      escape: () => { this.closeMenu(); this.remindFocus.focus(); },
    }[event.key];
    if (!act || !this.menu) return;
    cx.stop_propagation();
    act();
    cx.notify();
  }

  remind(listed, when, cx) {
    this.closeMenu();
    // Take the keyboard from the closed menu, even when the press changes nothing.
    this.handle.focus();
    this.takeOut(listed.id, () => remind(listed.id, when), "Could not set the reminder", cx,
      () => this.did(listed.id, "reminder_set"));
  }

  showNow(listed, cx) {
    this.press(cx, () => {
      this.track(removeReminder(listed.id), "Could not remove the reminder", cx, { done: () => this.expect(listed.id) });
    });
  }

  // ---------- Acting on the board ----------

  pin(listed, cx) {
    this.press(cx, () => {
      if (listed.pinned) return this.track(removeReaction(listed.id, "pin"), "Could not unpin", cx);
      this.track(react({ thread: listed.id }, "pin"), "Could not pin", cx, {
        done: () => this.engagement.did(listed.id, "reaction_set"),
      });
    });
  }

  pinWork(work, cx) {
    this.press(cx, () => {
      if (work.pinned) this.track(removeWorkReaction(work.id, "pin"), "Could not unpin", cx);
      else this.track(reactToWork(work, "pin"), "Could not pin", cx);
    });
  }

  dismissWork(work, cx) {
    this.takeOut(work.id, () => reactToWork(work, "dismiss"), "Could not dismiss", cx);
  }

  undone(row) {
    if (row.action === "reminder") this.expect(row.thread);
  }

  undoNewest(cx) {
    const row = newestUndo(this.answers, this.work, Date.now());
    if (row) this.undo(row, cx);
  }

  choose({ id, thread }, cx) {
    if (this.current !== id) this.engagement.step();
    this.show(id);
    this.handle.focus();
    this.engagement.show([], thread ?? null, Date.now());
    if (thread) this.engagement.open(thread);
    cx.notify();
  }

  // ---------- Keys ----------

  key(event, cx) {
    if (this.menu) return this.menuKey(event, cx);
    if (this.isTyping) {
      if (this.keyInNames(event, cx) || event.key !== "escape") return;
      cx.stop_propagation();
      return this.leaveField(cx);
    }
    const { control, alt, platform } = event.modifiers;
    if (control || alt || platform) return;
    const act = this.moveOf(event.key, cx) ?? (event.is_held ? null : this.actOf(event.key, cx));
    if (!act) return;
    cx.stop_propagation();
    act();
  }

  moveOf(key, cx) {
    // Space on a button presses the button.
    if (key === "space" && !this.handle.is_focused()) return null;
    return {
      j: () => this.step(1, cx),
      down: () => this.step(1, cx),
      k: () => this.step(-1, cx),
      up: () => this.step(-1, cx),
      pagedown: () => this.pageBy(1, cx),
      space: () => this.pageBy(1, cx),
      pageup: () => this.pageBy(-1, cx),
    }[key];
  }

  actOf(key, cx) {
    if (key === "z") return () => this.undoNewest(cx);
    const item = this.item;
    if (!item) return null;
    if (item.work) return this.workActOf(key, item.work, cx);
    return this.answerOfKey(key, item, cx) ?? {
      t: () => this.type(item.thread.id, this.fieldOf(item.thread.id, cx).reply),
      p: () => this.pin(item.thread, cx),
      d: () => this.dismiss(item.thread, cx),
    }[key];
  }

  workActOf(key, work, cx) {
    return {
      y: () => answersOf(work)[0]?.press(this, work, cx),
      p: () => this.pinWork(work, cx),
      d: () => this.dismissWork(work, cx),
    }[key];
  }

  answerOfKey(key, { thread, open: [attachment] }, cx) {
    if (!attachment) return null;
    const choices = choicesOf(attachment);
    const at = attachment.kind === "poll" ? (/^[1-9]$/.test(key) ? Number(key) - 1 : -1) : ["y", "n"].indexOf(key);
    const choice = choices[at];
    return choice ? () => this.answer(thread, attachment, choice, cx) : null;
  }

  // ---------- What follows a draw, or time ----------

  afterDraw(cx) {
    const now = Date.now();
    const pane = this.shownPane();
    this.takeKeyboard(pane);
    this.showOpening(cx);
    const current = this.item?.thread ?? null;
    if (current) this.fieldOf(current.id, cx);
    this.releaseFields();
    this.clearFloats();
    if (pane && this.ready) this.engagement.show(this.items.flatMap(({ thread }) => thread ?? []), current, now);
    else this.engagement.hide();
    this.engagement.sendDue(now);
  }

  shownPane() {
    if (!window()?.visible) return null;
    const tab = focused()?.tab;
    return panes().find((pane) => pane.mod === MOD && pane.tab === tab) ?? null;
  }

  takeKeyboard(pane) {
    const has = Boolean(pane?.focused);
    if (has && !this.hasPane && !this.isTyping) {
      // The click that opens the menu can also be the one that gives the pane the keyboard.
      if (this.menu) this.menu.focus();
      else this.handle.focus();
    }
    this.hasPane = has;
  }

  clearFloats() {
    const list = this.narrow ? { right: 0, bottom: LIST_HEIGHT } : { right: this.listWidth, bottom: 0 };
    setFloatClearance({ right: list.right, bottom: list.bottom + this.barHeight - EXTRA_FLOAT_GAP });
  }

  readMoreMerged(cx) {
    if (!this.ready || this.item || this.merged.length < this.mergedCount || this.scrollState().left > 500) return;
    this.mergedCount += MERGED_ROWS;
    cx.notify();
  }

  // ---------- Drawing ----------

  get narrow() {
    return this.width > 0 && this.width < NARROW;
  }

  get listWidth() {
    return Math.max(300, Math.round(this.width / 2.7));
  }

  get feedWidth() {
    return this.width - (this.narrow ? 0 : this.listWidth);
  }

  get textSize() {
    return 17;
  }

  // Aligns the answer bar with the column of the item.
  get barPadding() {
    return this.narrow ? 20 : Math.max(32, (this.feedWidth - 756) / 2);
  }

  feed(t) {
    const item = this.item;
    const [drawPage, drawBar] = item?.work ? [workPage, workBar] : [itemPage, answerBar];
    const content = item
      ? drawPage(t, item, this)
      : historyPage(t, this.merged, this, { empty: this.order.length === 0 && !this.failure });
    return v_flex().relative().flex_1().min_w(0).min_h(0)
      .child(div().id("inbox-item").w_full().flex_1().min_h(0).child(v_flex().id("inbox-scroll").size_full()
        .overflow_y_scrollbar().mode("hover").track_scroll(this.itemScroll)
        .child(div().absolute().top(this.markTop).left(0).size(1))
        .child(v_flex().id("inbox-content").w_full().flex_1().on_scroll_wheel((event, cx) => this.wheel(event, cx))
          .child(v_flex().w_full().max_w(820).mx_auto()
            .px(this.narrow ? 20 : 32).pt(this.narrow ? 22 : 30).pb(this.narrow ? 22 : 36)
            .children(content)))))
      .when(Boolean(item), (el) => el.child(div().id("inbox-answer").w_full().flex_none()
        .on_size_change(({ height }) => { this.barHeight = zoomed(height); })
        .child(drawBar(t, item, this))));
  }

  list(t) {
    const list = div().id("inbox-list").flex_none().min_h(0);
    return (this.narrow
      ? list.w_full().h(LIST_HEIGHT).border_t(2).border_color(t.solid)
      : list.w(this.listWidth).h_full().border_l(1).border_color(t.border))
      .child(v_flex().id("inbox-rows").size_full().overflow_y_scrollbar().mode("hover").track_scroll(this.listScroll)
        .children(listRows(t, this.items, this)).children(reminderSection(t, this.reminded, this)));
  }

  render(cx) {
    this.now = Date.now();
    this.read();
    if (this.revealRow) {
      this.revealRow = false;
      this.listScroll.scroll_to_item(this.order.indexOf(this.current));
    }
    this.followDraw(cx);
    const t = theme();
    const body = this.narrow ? v_flex() : h_flex().items_stretch();
    return v_flex().id("inbox").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4)
      .track_focus(this.handle)
      .on_key_down((event, cx) => this.key(event, cx))
      .on_size_change(({ width }, cx) => {
        this.width = zoomed(width);
        cx.notify();
      })
      .when(Boolean(this.failure), (el) => el.child(this.errorBar(t, "inbox-error")))
      .when(this.ready, (el) => el.child(body.w_full().flex_1().min_h(0).child(this.feed(t)).child(this.list(t))));
  }
}

export default class Inbox extends View {
  init(_props, cx) {
    this.part = props()?.part === "count" ? new PageCount() : new InboxPage(cx);
  }

  close() {
    this.part.close();
  }

  render(cx) {
    return this.part.render(cx);
  }
}
