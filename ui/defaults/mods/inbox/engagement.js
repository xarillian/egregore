// Records what the operator opens and passes over, which the ranking of the Inbox learns from.

const SEND_EVERY = 3000;
const OPENED_AFTER = 2000;

export class Engagement {
  // `record` sends a list of `{ thread, kind }`.
  constructor(record) {
    this.record = record;
    this.waiting = [];
    this.listed = new Set();
    this.sentAt = 0;
    this.item = null;
  }

  add(thread, kind) {
    this.waiting.push({ thread, kind });
  }

  // Tells what is on screen: the listed threads, and the current one or null.
  show(threads, current, now) {
    for (const { id } of threads) {
      if (this.listed.has(id)) continue;
      this.listed.add(id);
      this.add(id, "feed_impression");
    }
    if (this.item?.id !== current?.id) this.item = current && { id: current.id, since: now, openedAt: null };
    if (!this.item) return;
    if (this.item.openedAt === null && now - this.item.since >= OPENED_AFTER) this.open(current);
    else if (this.item.openedAt !== null && current.last_activity_at > this.item.openedAt) this.open(current);
  }

  // The page went off screen, so the time the current item was looked at starts over.
  hide() {
    if (this.item?.openedAt === null) this.item = null;
  }

  // The operator chose the thread, wrote to it, or answered it.
  open(thread) {
    if (this.item?.id === thread.id) {
      if (this.item.openedAt !== null && this.item.openedAt >= thread.last_activity_at) return;
      this.item.openedAt = thread.last_activity_at;
    }
    this.record([{ thread: thread.id, kind: "thread_opened" }]);
  }

  // The operator stepped away from the current item.
  step() {
    if (this.item && this.item.openedAt === null) this.add(this.item.id, "scroll_skip");
  }

  did(thread, kind) {
    this.record([{ thread, kind }]);
  }

  sendDue(now) {
    if (now - this.sentAt >= SEND_EVERY) this.send(now);
  }

  send(now) {
    this.sentAt = now;
    if (this.waiting.length) this.record(this.waiting.splice(0));
  }
}
