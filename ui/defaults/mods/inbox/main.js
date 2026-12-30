// The Inbox page: the ranked threads of egregore's board one at a time, a list of them beside, and the merged pull
// requests after the last one. A second copy with the prop `part: "count"` counts what waits for the operator.
import { View, div } from "gpui-kit";
import { h_flex, InputState, ScrollHandle, v_flex } from "gpui-base";
import {
  answer, inbox, mergedPullRequests, react, recordEngagement, remind, removeReaction, removeReminder, reply,
  setFloatClearance, setPageCount, thread, undo, waitingAnswers, work,
} from "egregore";
import { checking, focused, nextCommand, notify, panes, props, settings, shared, theme, window } from "herdr";
import { Engagement } from "./engagement.js";
import { historyPage } from "./history.js";
import { answerBar, itemPage } from "./item.js";
import {
  choicesOf, countOf, hasChanged, holdAnswers, issuePages, keptMerged, listedThreads, openAttachments, remindedThreads,
  replacementOf, subjectOf,
} from "./items.js";
import { listRows } from "./list.js";
import { RemindMenu, remindButton, reminderSection } from "./remind.js";

// A clone's path has the clone's name.
const MOD = "mods/inbox/".split("/")[1];
const HISTORY = "history";
// Where the `undo` mod tells which thread it took a reminder off.
const REMINDER_UNDONE = "inbox.reminder_undone";
const PAUSE = 500;
const GESTURE_ENDS = 150;
const TICK = 250;
const LISTED_WITHIN = 3000;
const MERGED_ROWS = 14;
const NARROW = 900;
const LIST_HEIGHT = 230;
const ONE_ROW_BAR = 60;
// The window and the undo bar leave 21 px below a float, and the page wants 10 above its answer bar.
const EXTRA_FLOAT_GAP = 11;

const minuteOf = (time) => Math.floor(time / 60_000);
const zoomed = (size) => size / (settings().zoom || 1);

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
    setPageCount(countOf(threads, this.held) || null);
    return div();
  }

  close() {}
}

class InboxPage {
  constructor(cx) {
    this.handle = cx.focus_handle();
    this.itemScroll = ScrollHandle.new();
    this.listScroll = ScrollHandle.new();
    this.engagement = new Engagement((events) => {
      // Events the daemon does not take are dropped: they only tune the ranking.
      if (!this.failure) recordEngagement(events).catch(() => {});
    });
    this.held = new Map();
    this.locked = new Set();
    this.fields = new Map();
    this.menu = null;
    this.remindFocus = cx.focus_handle();
    this.overRemindButton = false;
    // When the undo bar last took back a reminder. It is kept across restarts, so an earlier one counts as seen.
    this.undoneAt = shared(REMINDER_UNDONE)?.at ?? 0;
    // The thread that becomes the item once it is listed again.
    this.returning = null;
    this.order = [];
    // The first open attachment of each listed thread.
    this.asking = new Map();
    this.threads = [];
    this.merged = [];
    this.current = null;
    this.refusing = null;
    this.pausedUntil = 0;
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

  // ---------- What there is ----------

  isOnBoard(row) {
    if (!this.threads.some(({ id }) => id === row.thread)) return true;
    const read = thread(row.thread);
    if (read.running && read.error) return true;
    return read.thread?.attachments.some(({ id, verdict }) => id === row.attachment && verdict) ?? false;
  }

  read() {
    const now = Date.now();
    const listed = inbox();
    const { answers } = waitingAnswers();
    this.threads = listed.threads;
    this.failure = listed.error;
    this.ready = listed.running || listed.threads.length > 0;
    this.answers = answers;
    this.held = holdAnswers(this.held, answers, now, (row) => this.isOnBoard(row));
    for (const attachment of this.held.keys()) this.locked.delete(attachment);
    const threads = listedThreads(this.threads, this.held);
    this.reminded = remindedThreads(this.threads, this.held);
    this.follow(threads.map(({ id }) => id), now);
    this.followReminders(now);
    this.pages = issuePages(work().issues);
    this.items = threads.map((listed) => this.itemOf(listed));
    this.followQuestions(now);
    this.merged = keptMerged(this.merged, mergedPullRequests(this.mergedCount));
  }

  itemOf(listed) {
    const { thread: info, error } = thread(listed.id);
    const subject = subjectOf(listed, info);
    return {
      thread: listed,
      info,
      error,
      subject,
      // A thread of the factory is about a pull request, and on GitLab an issue can have the same number.
      pages: (listed.author_role !== "factory" && this.pages.get(subject?.project)) || new Map(),
      open: openAttachments(info, this.held),
      asks: listed.unresolved_attachments > 0,
      replies: this.answers.filter((row) => row.thread === listed.id && row.action === "reply" && row.state === "waiting"),
      field: this.fields.get(listed.id),
      refusing: this.refusing?.thread === listed.id,
    };
  }

  // Pauses the answers when the next question of a thread takes the place of one just answered.
  followQuestions(now) {
    const asking = new Map(this.items.filter(({ open }) => open.length).map(({ thread, open }) => [thread.id, open[0].id]));
    if ([...asking].some(([id, attachment]) => (this.asking.get(id) ?? attachment) !== attachment)) this.pausedUntil = now + PAUSE;
    this.asking = asking;
  }

  // Keeps the current item while the list changes around it.
  follow(ids, now) {
    if (this.order.some((id) => !ids.includes(id))) this.pausedUntil = now + PAUSE;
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
      this.pausedUntil = now + PAUSE;
      this.show(this.returning.thread);
    }
    if (listed || now >= this.returning.until) this.returning = null;
  }

  expect(thread) {
    this.returning = { thread, until: Date.now() + LISTED_WITHIN };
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
    this.reveal(0);
    const row = this.order.indexOf(id);
    if (row >= 0) this.revealRow = true;
  }

  get item() {
    return this.items.find(({ thread }) => thread.id === this.current);
  }

  // ---------- Stepping and scrolling ----------

  reveal(top) {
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
    this.reveal(direction > 0 ? Math.min(bottom, top + view * 1.9) : top - view * 0.9);
    cx.notify();
  }

  // Steps once in a gesture, and only when the item stood at that end as the gesture began.
  wheel(event, cx) {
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

  // ---------- Acting on the board ----------

  get state() {
    return this.ready && !this.failure ? "enabled" : "disabled";
  }

  // Runs what an answer button or key does, unless the board cannot be changed or the press may be meant for the item
  // that has just left.
  press(cx, act) {
    const now = Date.now();
    if (this.state === "disabled") return;
    if (now < this.pausedUntil) {
      this.pausedUntil = now + PAUSE;
      return;
    }
    // Take the keyboard from the pressed button, which may go with its item.
    this.handle.focus();
    act();
    cx.notify();
  }

  // Waits for `call`. A rejected one shows its reason under `title`.
  track(call, title, cx, { done, failed } = {}) {
    cx.spawn(async (cx) => {
      try {
        await call;
        done?.(cx);
      } catch (error) {
        failed?.();
        notify({ title, body: error.message, level: "error" });
      }
      cx.notify();
    });
  }

  answer(listed, attachment, choice, cx) {
    this.press(cx, () => {
      if (this.locked.has(attachment.id)) return;
      if (choice.asksReason) this.askReason(listed, attachment, cx);
      else this.sendAnswer(listed, attachment, choice.answer, cx);
    });
  }

  sendAnswer(listed, attachment, given, cx) {
    this.locked.add(attachment.id);
    this.engagement.open(listed);
    const unlock = () => this.locked.delete(attachment.id);
    this.track(answer(attachment.id, given), "Could not answer", cx, {
      failed: unlock,
      // The next read lists the answer, unless it was undone before that read.
      done: (cx) => cx.spawn(async (cx) => { await cx.sleep(LISTED_WITHIN); unlock(); }),
    });
  }

  askReason(listed, attachment, cx) {
    if (this.current !== listed.id) this.choose(listed, cx);
    this.refusing = { thread: listed.id, attachment };
    this.type(listed.id, this.fieldOf(listed.id, cx).reason);
  }

  dismiss(listed, cx) {
    this.takeOut(listed, () => react({ thread: listed.id }, "dismiss"), "Could not dismiss", "thread_dismissed", cx);
  }

  // Sends a change that takes the item out of the list, one at a time. A rejected one shows its reason under `title`.
  takeOut(listed, change, title, engagement, cx) {
    this.press(cx, () => {
      if (this.locked.has(listed.id)) return;
      this.locked.add(listed.id);
      const unlock = () => this.locked.delete(listed.id);
      this.track(change(), title, cx, {
        done: () => { unlock(); this.engagement.did(listed.id, engagement); },
        failed: unlock,
      });
    });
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
    this.press(cx, () => { this.menu = new RemindMenu(listed.id, cx); });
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
    this.takeOut(listed, () => remind(listed.id, when), "Could not set the reminder", "reminder_set", cx);
  }

  showNow(listed, cx) {
    this.press(cx, () => {
      this.track(removeReminder(listed.id), "Could not remove the reminder", cx, { done: () => this.expect(listed.id) });
    });
  }

  pin(listed, cx) {
    this.press(cx, () => {
      if (listed.pinned) return this.track(removeReaction(listed.id, "pin"), "Could not unpin", cx);
      this.track(react({ thread: listed.id }, "pin"), "Could not pin", cx, {
        done: () => this.engagement.did(listed.id, "reaction_set"),
      });
    });
  }

  undo(row, cx) {
    if (this.state === "disabled") return;
    this.handle.focus();
    this.track(undo(row.id), "Could not undo", cx, {
      done: () => { if (row.action === "reminder") this.expect(row.thread); },
    });
  }

  undoNewest(cx) {
    const row = this.answers.findLast(({ state, undo_until }) => state !== "not_applied" && undo_until > Date.now());
    if (row) this.undo(row, cx);
  }

  choose(listed, cx) {
    if (this.current !== listed.id) this.engagement.step();
    this.show(listed.id);
    this.handle.focus();
    this.engagement.show([], listed, Date.now());
    this.engagement.open(listed);
    cx.notify();
  }

  // ---------- The reply field ----------

  fieldOf(id, cx) {
    if (!this.fields.has(id)) {
      const field = {
        reply: InputState.new({ placeholder: "Reply" }),
        reason: InputState.new({ placeholder: "Why is it refused?" }),
      };
      for (const input of [field.reply, field.reason]) {
        input.on("submit", (_event, cx) => this.send(id, cx));
        input.on("focus", () => this.startTyping(id));
        input.on("blur", () => { this.typing = null; });
      }
      this.fields.set(id, field);
      cx.notify();
    }
    return this.fields.get(id);
  }

  type(id, input) {
    input.focus();
    // The focus event comes a frame later. Until then, a letter would answer the item.
    this.startTyping(id);
  }

  // The events of a field come late, after the page may have taken the keyboard back.
  get isTyping() {
    return Boolean(this.typing) && !this.handle.is_focused();
  }

  startTyping(id) {
    this.typing = id;
    const listed = this.threads.find((thread) => thread.id === id);
    if (listed) this.engagement.open(listed);
  }

  // Keeps a field while its thread is listed or could come back with an undo.
  releaseFields() {
    for (const [id, field] of this.fields) {
      if (this.threads.some((thread) => thread.id === id) || this.answers.some((row) => row.thread === id)) continue;
      field.reply.release();
      field.reason.release();
      this.fields.delete(id);
    }
  }

  send(id, cx) {
    const field = this.fields.get(id);
    const listed = this.threads.find((thread) => thread.id === id);
    if (!field || !listed || this.state === "disabled") return;
    if (this.refusing?.thread === id) return this.sendReason(listed, field, cx);
    const text = field.reply.value().trim();
    if (!text) return;
    field.reply.set_value("");
    this.track(reply(id, text), "Could not reply", cx, {
      done: () => this.engagement.did(id, "reply_sent"),
      failed: () => { if (!field.reply.value()) field.reply.set_value(text); },
    });
  }

  pressSend(id, cx) {
    this.handle.focus();
    this.send(id, cx);
  }

  sendReason(listed, field, cx) {
    const { attachment } = this.refusing;
    const note = field.reason.value().trim();
    if (!note || this.locked.has(attachment.id)) return;
    this.refusing = null;
    this.handle.focus();
    this.sendAnswer(listed, attachment, { verdict: "refuse", note }, cx);
    cx.notify();
  }

  leaveField(cx) {
    this.refusing = null;
    this.handle.focus();
    cx.notify();
  }

  // ---------- Keys ----------

  key(event, cx) {
    if (this.menu) return this.menuKey(event, cx);
    if (this.isTyping) {
      if (event.key !== "escape") return;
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
    return this.answerOfKey(key, item, cx) ?? {
      t: () => this.type(item.thread.id, this.fieldOf(item.thread.id, cx).reply),
      p: () => this.pin(item.thread, cx),
      d: () => this.dismiss(item.thread, cx),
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
    if (this.item) this.fieldOf(this.item.thread.id, cx);
    this.releaseFields();
    this.clearFloats();
    if (pane && this.ready) this.engagement.show(this.items.map(({ thread }) => thread), this.item?.thread ?? null, now);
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

  feed(t) {
    const item = this.item;
    const content = item
      ? itemPage(t, item, this)
      : historyPage(t, this.merged, { empty: this.order.length === 0 && !this.failure, narrow: this.narrow, now: this.now });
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
        .child(answerBar(t, item, this))));
  }

  list(t) {
    const list = div().id("inbox-list").flex_none().min_h(0);
    return (this.narrow
      ? list.w_full().h(LIST_HEIGHT).border_t(2).border_color(t.solid)
      : list.w(this.listWidth).h_full().border_l(1).border_color(t.border))
      .child(v_flex().id("inbox-rows").size_full().overflow_y_scrollbar().mode("hover").track_scroll(this.listScroll)
        .children(listRows(t, this.items, this)).children(reminderSection(t, this.reminded, this)));
  }

  error(t) {
    return div().id("inbox-error").w_full().flex_none().px(this.narrow ? 20 : 32).py(10).border_b(1).border_color(t.border)
      .text_color(t.red_text).child(this.failure);
  }

  render(cx) {
    this.now = Date.now();
    this.read();
    if (this.revealRow) {
      this.revealRow = false;
      this.listScroll.scroll_to_item(this.order.indexOf(this.current));
    }
    if (!checking()) cx.spawn(async (cx) => {
      // A task starts during the draw, which can neither focus nor ask for another draw.
      await cx.sleep(0);
      this.afterDraw(cx);
    });
    const t = theme();
    const body = this.narrow ? v_flex() : h_flex().items_stretch();
    return v_flex().id("inbox").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4)
      .track_focus(this.handle)
      .on_key_down((event, cx) => this.key(event, cx))
      .on_size_change(({ width }, cx) => {
        this.width = zoomed(width);
        cx.notify();
      })
      .when(Boolean(this.failure), (el) => el.child(this.error(t)))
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
