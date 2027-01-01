// Answers threads of the board from a page: the answers, the reply field, and the pause after an item leaves.
import { div } from "gpui-kit";
import { InputState } from "gpui-base";
import {
  answer, approvePullRequest, mentionNames, react, removeFromQueue, reply, sendBackPullRequest, start, thread, undo,
  waitingAnswers, work,
} from "egregore";
import { checking, notify, settings } from "herdr";
import { knownIssues } from "./item.js";
import { holdAnswers, issuePages, openAttachments, pagesFor, subjectOf } from "./items.js";
import { projectOf } from "./mentions.js";
import { Picker } from "./picker.js";

const PAUSE = 500;
export const LISTED_WITHIN = 3000;

export const minuteOf = (time) => Math.floor(time / 60_000);
export const zoomed = (size) => size / (settings().zoom || 1);

// The part that the pages that answer threads share. A page sets `threads`, `failure`, and `ready` at each read, and
// overrides the members that come first where it differs.
export class AnsweringPage {
  constructor(cx) {
    this.handle = cx.focus_handle();
    this.held = new Map();
    this.locked = new Set();
    this.fields = new Map();
    this.picker = new Picker();
    if (!checking()) this.picker.listen(cx);
    // The first open attachment of each listed thread.
    this.asking = new Map();
    this.threads = [];
    this.answers = [];
    this.refusing = null;
    this.pausedUntil = 0;
  }

  // The operator worked with a thread.
  opened(_listed) {}

  // The operator undid what the daemon held as `row`.
  undone(_row) {}

  // The board took a reply, a reaction, a dismissal, or a reminder. `kind` is an `EngagementKind`.
  did(_thread, _kind) {}

  // Puts a thread on screen before its reply field takes the keyboard.
  reveal(_listed, _cx) {}

  // Whether the item under the pointer is on its way in or out. Nothing answers it then.
  get isMoving() {
    return false;
  }

  // The size of what a thread says, in pixels.
  get textSize() {
    return 15;
  }

  // ---------- What there is ----------

  // Reads the answers that wait, and the known issues with their web pages.
  readAnswers(now) {
    this.answers = waitingAnswers().answers;
    this.held = holdAnswers(this.held, this.answers, now, (row) => this.isOnBoard(row));
    for (const attachment of this.held.keys()) this.locked.delete(attachment);
    const { issues } = work();
    this.issuesById = new Map(issues.map((issue) => [issue.id, issue]));
    this.pages = issuePages(issues);
    this.uniquePages = issuePages(issues.filter((issue) => issue.unique_key));
    this.known = new Map(knownIssues().filter(({ url }) => url).map((issue) => [issue.url, issue]));
  }

  isOnBoard(row) {
    if (!this.threads.some(({ id }) => id === row.thread)) return true;
    const read = thread(row.thread);
    if (read.running && read.error) return true;
    return read.thread?.attachments.some(({ id, verdict }) => id === row.attachment && verdict) ?? false;
  }

  // What a page draws of a listed thread.
  itemOf(listed) {
    const { thread: info, error } = thread(listed.id);
    const subject = subjectOf(listed, info, [...this.pages.keys()]);
    return {
      id: listed.id,
      thread: listed,
      info,
      error,
      subject,
      pages: pagesFor(subject, this.pages, this.uniquePages),
      open: openAttachments(info, this.held),
      asks: listed.unresolved_attachments > 0,
      replies: this.answers.filter((row) => row.thread === listed.id && row.action === "reply" && row.state === "waiting"),
      textSize: this.textSize,
      field: this.fields.get(listed.id),
      refusing: this.refusing?.thread === listed.id,
    };
  }

  // What a page draws of a pull request or an issue that is no thread.
  workItemOf(work) {
    const subject = { project: work.project, kind: work.kind === "under_specified_issue" ? "issue" : "pull_request" };
    return { id: work.id, work, open: [], pages: pagesFor(subject, this.pages, this.uniquePages), textSize: this.textSize };
  }

  // Drops the next press if it comes soon, since it may be meant for the item that has just left.
  pauseAnswers(now) {
    this.pausedUntil = now + PAUSE;
  }

  // Pauses the answers when the next question of a thread takes the place of one just answered.
  followQuestions(now) {
    const asking = new Map(this.items.filter(({ open }) => open.length).map(({ thread, open }) => [thread.id, open[0].id]));
    if ([...asking].some(([id, attachment]) => (this.asking.get(id) ?? attachment) !== attachment)) this.pauseAnswers(now);
    this.asking = asking;
  }

  // ---------- Drawing ----------

  // Calls `afterDraw` once this draw is over.
  followDraw(cx) {
    if (checking()) return;
    cx.spawn(async (cx) => {
      // A task starts during the draw, which can neither focus nor ask for another draw.
      await cx.sleep(0);
      this.afterDraw(cx);
    });
  }

  errorBar(t, id, failure = this.failure) {
    return div().id(id).w_full().flex_none().px(this.barPadding).py(10).border_b(1).border_color(t.border)
      .text_color(t.red_text).child(failure);
  }

  // ---------- Acting on the board ----------

  get state() {
    return this.ready && !this.failure ? "enabled" : "disabled";
  }

  // Whether a press comes while the items move, or so soon after an item left that it may be meant for that one. Each
  // press of the second kind starts the pause again.
  dropsPress() {
    if (this.isMoving) return true;
    const now = Date.now();
    if (now >= this.pausedUntil) return false;
    this.pauseAnswers(now);
    return true;
  }

  openWork(work, cx) {
    // Not a `press`, which does nothing without the daemon.
    if (work.url && !this.dropsPress()) cx.open_url(work.url);
  }

  approveWork(work, cx) {
    this.takeOut(work.id, () => approvePullRequest(work), "Could not approve", cx);
  }

  sendBackWork(work, cx) {
    this.takeOut(work.id, () => sendBackPullRequest(work), "Could not send back", cx);
  }

  startWork(work, cx) {
    this.takeOut(work.id, () => start(work.issue, { skip: ["triage"] }), "Could not start", cx);
  }

  removeWork(work, cx) {
    this.takeOut(work.id, () => removeFromQueue(work.issue), "Could not remove", cx);
  }

  // Sends a change of an issue from a button that no other one takes the place of. A rejected one shows its reason under
  // `title`.
  changeIssue(change, title, cx) {
    if (this.state === "disabled") return;
    this.handle.focus();
    this.track(change(), title, cx);
    cx.notify();
  }

  // Runs what an answer button or key does, unless the board cannot be changed or the press may be meant for the item
  // that has just left.
  press(cx, act) {
    if (this.state === "disabled" || this.dropsPress()) return;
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
    this.opened(listed);
    const unlock = () => this.locked.delete(attachment.id);
    this.track(answer(attachment.id, given), "Could not answer", cx, {
      failed: unlock,
      // The next read lists the answer, unless it was undone before that read.
      done: (cx) => cx.spawn(async (cx) => { await cx.sleep(LISTED_WITHIN); unlock(); }),
    });
  }

  askReason(listed, attachment, cx) {
    this.reveal(listed, cx);
    this.refusing = { thread: listed.id, attachment };
    this.type(listed.id, this.fieldOf(listed.id, cx).reason);
  }

  dismiss({ id }, cx) {
    this.takeOut(id, () => react({ thread: id }, "dismiss"), "Could not dismiss", cx, () => this.did(id, "thread_dismissed"));
  }

  // Sends a change that takes an item out of the list, once however often it is pressed. A rejected one shows its reason
  // under `title`.
  takeOut(id, change, title, cx, done = () => {}) {
    this.press(cx, () => {
      if (this.locked.has(id)) return;
      this.locked.add(id);
      const unlock = () => this.locked.delete(id);
      this.track(change(), title, cx, { done: () => { unlock(); done(); }, failed: unlock });
    });
  }

  undo(row, cx) {
    if (this.state === "disabled") return;
    this.handle.focus();
    this.track(undo(row.id), "Could not undo", cx, { done: () => this.undone(row) });
  }

  // ---------- The reply field ----------

  fieldOf(id, cx) {
    if (!this.fields.has(id)) {
      const field = {
        reply: InputState.new({ placeholder: "Reply, or type @ for an agent" }),
        reason: InputState.new({ placeholder: "Why is it refused?" }),
      };
      for (const input of [field.reply, field.reason]) {
        input.on("submit", (_event, cx) => this.send(id, cx));
        input.on("focus", () => this.startTyping(id));
        input.on("blur", (_event, cx) => {
          this.typing = null;
          this.closeNames(cx);
        });
      }
      field.reply.on("change", (_event, cx) => {
        if (this.picker.open(field.reply)) cx.notify();
      });
      this.fields.set(id, field);
      cx.notify();
    }
    return this.fields.get(id);
  }

  // Reads who the reply to `item` can mention. The list closes when another item takes the place of the one typed in.
  listNames(item) {
    const { names } = mentionNames();
    if (this.picker.field !== item?.field?.reply) this.picker.close();
    this.picker.list(names, item && projectOf(item.thread, item.subject, names));
  }

  closeNames(cx) {
    if (!this.picker.field) return;
    this.picker.close();
    cx.notify();
  }

  // Gives `event` to the open list of names. Returns whether the list took it.
  keyInNames(event, cx) {
    if (!this.picker.key(event.key)) return false;
    cx.stop_propagation();
    cx.notify();
    return true;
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
    if (listed) this.opened(listed);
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
    if (!field || !listed || this.state === "disabled" || this.isMoving) return;
    if (this.refusing?.thread === id) return this.sendReason(listed, field, cx);
    // The field gives Enter as a submit, which picks a name while the list is open.
    if (this.picker.choose()) return cx.notify();
    const text = field.reply.value().trim();
    if (!text) return;
    field.reply.set_value("");
    this.track(reply(id, text), "Could not reply", cx, {
      done: () => this.did(id, "reply_sent"),
      failed: () => { if (!field.reply.value()) field.reply.set_value(text); },
    });
  }

  pressSend(id, cx) {
    this.handle.focus();
    this.picker.close();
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
}
