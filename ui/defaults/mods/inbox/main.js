// The Inbox page: the ranked threads of egregore's board, held pull requests, and under-specified issues one at a time,
// a list of them beside, and the merged pull requests after the last one. A second copy with the prop `part: "count"`
// counts what waits for the operator.
import { View, div } from "gpui-kit";
import { h_flex, ScrollHandle, v_flex } from "gpui-base";
import {
  inbox, mergedPullRequests, pullRequestChanges, react, reactToWork, recordEngagement, remind, removeReaction, removeReminder,
  removeWorkReaction, setFloatClearance, setPageCount, SnapScroll, snapBy, snapPosition, snapTo, waitingAnswers,
  workForOperator,
} from "egregore";
import { checking, focused, nextCommand, panes, props, shared, theme, window } from "herdr";
import { AnsweringPage, LISTED_WITHIN, minuteOf, zoomed } from "./answering.js";
import { Divider } from "./divider.js";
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
const FEED = "inbox-feed";
// Where the `undo` mod tells which thread it took a reminder off.
const REMINDER_UNDONE = "inbox.reminder_undone";
// As `GESTURE_END` of the `SnapScroll` that holds the feed, so that both take the same events as one gesture.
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
    // The thread that the feed goes to once it is listed again.
    this.returning = null;
    this.order = [];
    // The item that another page asked for, until the page shows it.
    this.opening = null;
    this.work = [];
    this.merged = [];
    // The item in the middle of the feed, and the one that the feed comes to rest on.
    this.current = null;
    this.destination = null;
    // An item to go to once the feed has it.
    this.next = null;
    // What each item keeps while it is on screen or can be next: its `ScrollHandle`, the place that `mark` has it reveal,
    // and the end that the page put it at last.
    this.scrolls = new Map();
    // Where the destination starts: at its "top", or at its "end" after a step back.
    this.arrivesAt = "top";
    this.leavesField = false;
    this.bars = new Map();
    this.mergedCount = MERGED_ROWS;
    this.width = 0;
    this.height = 0;
    this.listDivider = new Divider("list", "right", { rest: 420 });
    this.lowListDivider = new Divider("low-list", "bottom", { least: 90 });
    // The last notch or gesture: when it went on, and whether the item under the pointer stood at an end before it.
    this.gesture = { last: 0, atTop: false, atEnd: false };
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
    if (this.destination !== listed.id) this.choose({ id: listed.id, thread: listed }, cx, "instant");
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
    // Before the first answer of the daemon, the list is not known to be empty.
    if (this.ready || this.destination) this.follow(placed.map(({ id }) => id), now);
    this.followReminders(now);
    this.followFeed();
    if (!this.isMoving) this.placeNeighbors(this.nearItems());
    this.items = placed.map(({ thread, work }) => (thread ? this.itemOf(thread) : this.workItemOf(work)));
    this.followQuestions(now);
    this.followOpen();
    const shown = this.itemAt(this.destination);
    this.listNames(shown?.thread && shown);
    this.merged = keptMerged(this.merged, mergedPullRequests(this.mergedCount));
  }

  // Keeps the feed on its item while the list changes around it.
  follow(ids, now) {
    if (this.order.some((id) => !ids.includes(id))) this.pauseAnswers(now);
    const before = this.order;
    this.order = ids;
    if (this.destination === HISTORY ? before.length === 0 && ids.length > 0 : !ids.includes(this.destination)) {
      const id = replacementOf(this.destination, before, ids) ?? ids[0] ?? HISTORY;
      // The feed has the items of the last draw, and none before the first one.
      if (!this.destination || id === HISTORY || before.includes(id)) this.goTo(id, "instant");
      else this.next = id;
    }
  }

  // Follows the feed, which the wheel and a touchpad move without the page.
  followFeed() {
    const places = this.places;
    const { at, to } = snapPosition(FEED);
    if (!this.next && places.includes(to) && to !== this.destination) {
      this.engagement.step();
      const back = places.indexOf(to) < places.indexOf(this.destination);
      this.leaveFor(to);
      this.arriveAt(back ? "end" : "top");
    }
    const current = places.includes(at) ? at : this.destination;
    if (current !== this.current) this.revealRow = this.order.includes(current);
    this.current = current;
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
      this.next = this.returning.thread;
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
    if (!item || (isShown && this.destination !== thread)) {
      this.opening = null;
      return;
    }
    if (!isShown) {
      this.choose(item, cx, "instant");
      this.opening.isShown = true;
    }
    if (refuse && !item.info) return;
    this.opening = null;
    if (!refuse || !item.open.length) return;
    this.askReason(item.thread, item.open[0], cx);
    cx.notify();
  }

  goTo(id, behavior) {
    this.leaveFor(id);
    // A press on the title of the current item takes it back to its top.
    const scroll = this.scrolls.get(id);
    if (scroll) scroll.standsAt = null;
    this.arriveAt("top");
    snapTo(FEED, id, behavior);
  }

  // Closes what belongs to the item before the destination `id`.
  leaveFor(id) {
    if (this.destination === id) return;
    if (this.menu && this.menu.thread !== id) {
      this.closeMenu();
      // The next draw gives the page the keyboard of the closed menu.
      this.hasPane = false;
    }
    // The button of the item before goes without a hover event.
    this.overRemindButton = false;
    if (this.refusing?.thread !== id) this.refusing = null;
    this.picker.close();
    this.leavesField = true;
    const left = this.scrolls.get(this.destination);
    if (left) left.standsAt = null;
    this.destination = id;
  }

  itemAt(id) {
    return this.items.find((item) => item.id === id);
  }

  get item() {
    return this.itemAt(this.current);
  }

  // What the feed shows, in order.
  get places() {
    return [...this.order, HISTORY];
  }

  // The items from the one before what the feed shows to the one after where it goes.
  nearItems() {
    const places = this.places;
    const shown = [this.current, this.destination].map((id) => places.indexOf(id)).filter((at) => at >= 0);
    return places.slice(Math.max(0, Math.min(...shown) - 1), Math.max(...shown) + 2);
  }

  get isMoving() {
    return snapPosition(FEED).moving;
  }

  // ---------- Stepping and scrolling ----------

  // Scrolls an item until the px `mark` of its content is in view, or its "end".
  scrollTo(id, mark) {
    const scroll = this.scrolls.get(id);
    if (!scroll) return;
    scroll.mark = mark;
    scroll.handle.scroll_to_item(0);
  }

  // Puts an item at its "top" or its "end", unless the page did so last.
  standAt(id, end) {
    const scroll = this.scrolls.get(id);
    if (!scroll || scroll.standsAt === end) return;
    scroll.standsAt = end;
    this.scrollTo(id, end === "end" ? "end" : 0);
  }

  arriveAt(end) {
    this.arrivesAt = end;
    this.standAt(this.destination, end);
  }

  scrollState(id) {
    const handle = this.scrolls.get(id)?.handle;
    if (!handle) return { top: 0, view: 0, height: 0, left: Infinity, atTop: true, atEnd: true };
    const top = handle.offset().y;
    const view = handle.viewport_size().height;
    const height = handle.content_size().height;
    const left = height - top - view;
    return { top, view, height, left, atTop: top <= 1, atEnd: left <= 1 };
  }

  step(direction) {
    if (snapBy(FEED, direction)) this.followFeed();
  }

  pageBy(direction, cx) {
    const { top, view, height, atTop, atEnd } = this.scrollState(this.destination);
    // An item on its way in is only known to stand where a step enters it. A key held on would pass it unread.
    const isEntering = this.isMoving || !view;
    const isBack = direction < 0 === (this.arrivesAt === "top");
    if (isEntering ? isBack : direction > 0 ? atEnd : atTop) return this.step(direction);
    if (isEntering) return;
    this.picker.close();
    this.scrollTo(this.destination, Math.max(0, direction > 0 ? Math.min(height - 1, top + view * 1.9) : top - view * 0.9));
    cx.notify();
  }

  // Notes where an item stands before it scrolls. A notch counts by itself, and a gesture as a whole. A second swipe can
  // begin while the momentum of the first still arrives.
  beforeWheel(id, event) {
    const now = Date.now();
    const isNotch = Math.abs(event.delta_lines?.y ?? 0) >= 1;
    const begins = isNotch || event.touch_phase === "started" || now - this.gesture.last >= GESTURE_ENDS;
    const { atTop, atEnd } = begins ? this.scrollState(id) : this.gesture;
    this.gesture = { last: now, atTop, atEnd };
  }

  // Gives the feed only a notch or a gesture that began at that end of the item.
  afterWheel(event, cx) {
    this.closeNames(cx);
    if (!(event.delta.y > 0 ? this.gesture.atTop : this.gesture.atEnd)) cx.stop_propagation();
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
    const row = newestUndo([...this.answers, ...pullRequestChanges().changes], this.work, Date.now());
    if (row) this.undo(row, cx);
  }

  choose({ id, thread }, cx, behavior = "smooth") {
    if (this.destination !== id) this.engagement.step();
    this.goTo(id, behavior);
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
      j: () => this.step(1),
      down: () => this.step(1),
      k: () => this.step(-1),
      up: () => this.step(-1),
      pagedown: () => this.pageBy(1, cx),
      space: () => this.pageBy(1, cx),
      pageup: () => this.pageBy(-1, cx),
    }[key];
  }

  actOf(key, cx) {
    if (key === "z") return () => this.undoNewest(cx);
    const item = this.item;
    if (!item || this.isMoving) return null;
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
    this.goToNext(cx);
    this.showOpening(cx);
    this.leaveOtherField();
    this.prepareNear(cx);
    this.releaseFields();
    const current = this.itemAt(this.destination)?.thread ?? null;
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

  goToNext(cx) {
    const id = this.next;
    if (!id) return;
    this.next = null;
    // The thread can have left again since it was listed.
    if (this.places.includes(id)) this.goTo(id, "instant");
    cx.notify();
  }

  // Takes the keyboard from a field or a button of the item before, which would keep the keys while it is off screen.
  leaveOtherField() {
    if (!this.leavesField) return;
    if (this.hasPane && !this.menu && this.typing !== this.destination) this.handle.focus();
    // A press during the slide can give the keyboard to that item again.
    this.leavesField = this.isMoving;
  }

  // Gives the items that can be on screen next what a draw cannot create, and takes it from the others.
  prepareNear(cx) {
    const near = this.nearItems();
    for (const id of near) {
      if (this.itemAt(id)?.thread) this.fieldOf(id, cx);
      if (this.scrolls.has(id)) continue;
      this.scrolls.set(id, { handle: ScrollHandle.new(), mark: 0, standsAt: "top" });
      this.standAt(id, this.entersAt(id, near));
      cx.notify();
    }
    for (const [id, { handle }] of this.scrolls) {
      if (near.includes(id)) continue;
      handle.release();
      this.scrolls.delete(id);
      this.bars.delete(id);
    }
  }

  // The end of an item that a step enters it at.
  entersAt(id, near) {
    if (id === this.destination) return this.arrivesAt;
    return near.indexOf(id) < near.indexOf(this.destination) ? "end" : "top";
  }

  placeNeighbors(near) {
    for (const id of near) if (id !== this.destination) this.standAt(id, this.entersAt(id, near));
  }

  clearFloats() {
    const barHeight = this.bars.get(this.destination) ?? ONE_ROW_BAR;
    const list = this.narrow ? { right: 0, bottom: this.listHeight } : { right: this.listWidth, bottom: 0 };
    setFloatClearance({ right: list.right, bottom: list.bottom + barHeight - EXTRA_FLOAT_GAP });
  }

  readMoreMerged(cx) {
    if (!this.ready || this.current !== HISTORY || this.isMoving || this.merged.length < this.mergedCount) return;
    if (this.scrollState(HISTORY).left > 500) return;
    this.mergedCount += MERGED_ROWS;
    cx.notify();
  }

  // ---------- Drawing ----------

  get narrow() {
    return this.width > 0 && this.width < NARROW;
  }

  get listWidth() {
    return this.listDivider.size(Math.max(300, Math.round(this.width / 2.7)), this.width);
  }

  get listHeight() {
    return this.lowListDivider.size(LIST_HEIGHT, this.height);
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
    const near = this.nearItems();
    const pages = this.places.map((id) => (near.includes(id) ? this.page(t, id) : div()));
    return v_flex().relative().flex_1().min_w(0).min_h(0)
      .child(SnapScroll.new(FEED, { items: this.places }).children(pages));
  }

  // One item with its answer bar, or the merged pull requests.
  page(t, id) {
    const item = this.itemAt(id);
    const scroll = this.scrolls.get(id);
    const mark = scroll?.mark ?? 0;
    const [drawPage, drawBar] = item?.work ? [workPage, workBar] : [itemPage, answerBar];
    const content = item
      ? drawPage(t, item, this)
      : historyPage(t, this.merged, this, { empty: this.order.length === 0 && !this.failure });
    return v_flex().size_full().on_scroll_wheel((event, cx) => this.afterWheel(event, cx))
      .child(div().id("inbox-item").w_full().flex_1().min_h(0)
        .child(v_flex().id("inbox-scroll").size_full().overflow_y_scrollbar().mode("hover")
          .when(Boolean(scroll), (el) => el.track_scroll(scroll.handle))
          .child(div().absolute().left(0).size(1)
            .when(mark === "end", (el) => el.bottom(0)).when(mark !== "end", (el) => el.top(mark)))
          .child(v_flex().id("inbox-content").w_full().flex_1().on_scroll_wheel((event) => this.beforeWheel(id, event))
            .child(v_flex().w_full().max_w(820).mx_auto()
              .px(this.narrow ? 20 : 32).pt(this.narrow ? 22 : 30).pb(this.narrow ? 22 : 36)
              .children(content)))))
      .when(Boolean(item), (el) => el.child(div().id("inbox-answer").w_full().flex_none()
        .on_scroll_wheel((event) => this.beforeWheel(id, event))
        .on_size_change(({ height }) => { this.bars.set(id, zoomed(height)); })
        .child(drawBar(t, item, this))));
  }

  list(t) {
    const list = div().id("inbox-list").flex_none().min_h(0);
    return (this.narrow
      ? list.w_full().h(this.listHeight).border_t(2).border_color(t.solid)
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
    const divider = this.narrow ? this.lowListDivider : this.listDivider;
    return v_flex().id("inbox").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4)
      .track_focus(this.handle)
      .on_key_down((event, cx) => this.key(event, cx))
      .on_size_change(({ width, height }, cx) => {
        this.width = zoomed(width);
        this.height = zoomed(height);
        cx.notify();
      })
      .when(Boolean(this.failure), (el) => el.child(this.errorBar(t, "inbox-error")))
      .when(this.ready, (el) => el.child(body.relative().w_full().flex_1().min_h(0)
        .child(this.feed(t)).child(this.list(t)).child(divider.draw())));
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
