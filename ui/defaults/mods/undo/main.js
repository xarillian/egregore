// The undo bar: one for each reply, answer, reminder, or dismissal that can be undone, one for the last change of the
// daemon itself, and one for each change of an archon, an issue, or a held pull request, with the time left to undo it. An answer or a change
// that was not applied stays until it is sent again or discarded. A layout floats it with "frame": "none".

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { notify, setShared, settings, theme } from "herdr";
import { archons, daemon, issueChanges, pullRequestChanges, sendAgain, undo, waitingAnswers, workForOperator } from "egregore";

const VERBS = { approve: "Approve", refuse: "Refuse", revise: "Revise", ack: "Acknowledge", dismiss: "Dismiss" };
const REMINDERS = {
  in_an_hour: "in an hour",
  tomorrow_morning: "tomorrow morning",
  when_something_changes: "when something changes",
};

function shown(row) {
  return row.action === "reply" || row.action === "choice" || row.action === "reminder" || row.action in VERBS;
}

function label(row) {
  if (row.action === "reply") return row.state === "not_applied" ? `Reply: ${row.title}` : "Sending reply";
  if (row.action === "reminder") return `Reminder: ${REMINDERS[row.choice]}`;
  return `${row.action === "choice" ? row.choice : VERBS[row.action]}: ${row.title}`;
}

function daemonLabel({ change, stopping, stopped }) {
  if (change.to === "polling") return "Starting daemon";
  if (change.to === "paused") return "Paused daemon";
  const asked = stopping + stopped;
  return asked ? `Asked ${asked} ${asked === 1 ? "agent" : "agents"} to stop` : "Stopped daemon";
}

// What a bar draws. `reason` is why an answer was not applied, and null while there is time to undo.
function answerBar(row) {
  const lost = row.state === "not_applied";
  const text = lost ? `Not applied. ${label(row)}` : label(row);
  const reminded = row.action === "reminder" ? row.thread : null;
  return { id: row.id, text, reminded, reason: lost ? row.reason : null, until: row.undo_until, time: row.undo_ms };
}

const ARCHON_VERBS = { wake: (name) => `Waking ${name}`, message: (name) => `Sending to ${name}`, dismiss: () => "Dismissed a message" };

function archonBar({ id, kind, archon, undo_until, undo_ms }) {
  return { id, text: ARCHON_VERBS[kind](shortArchonName(archon)), reason: null, until: undo_until, time: undo_ms };
}

// An archon of a project is called `<owner>__<repo>__<name>`. `___<code point>-` in a part stands for a character that the
// name of an archon cannot have there.
function shortArchonName(name) {
  const parts = name.split(/(?<!_)__(?=[^_]|___)/);
  if (parts.length < 3) return name;
  return parts.at(-1).replace(/___([0-9a-f]+)-/g, (_, code) => String.fromCodePoint(parseInt(code, 16)));
}

function daemonBar(read) {
  const { id, undo_until, undo_ms } = read.change;
  return { id, text: daemonLabel(read), reason: null, until: undo_until, time: undo_ms };
}

const ISSUE_TEXTS = {
  start: (key) => `Starting ${key}`,
  pause: (key) => `Paused ${key}`,
  resume: (key) => `Resuming ${key}`,
  hold: (key) => `Holding ${key} for review`,
  release: (key) => `Hold removed from ${key}`,
  addToQueue: (key) => `Added ${key}`,
  removeFromQueue: (key) => `Removed ${key}`,
  bringBackRemoved: (key) => `Brought back ${key}`,
};

function issueBar({ id, action, issue, state, undo_until, undo_ms }) {
  const lost = state === "not_applied";
  const text = ISSUE_TEXTS[action](issue);
  const reason = lost ? "The daemon stopped before the undo time ended." : null;
  return { id, text: lost ? `Not applied. ${text}` : text, reason, until: undo_until, time: undo_ms };
}

const PULL_REQUEST_TEXTS = {
  approvePullRequest: (key) => `Approving ${key}`,
  sendBackPullRequest: (key) => `Sending back ${key}`,
};

// The reason stands in the text, since it says why nothing was approved.
function pullRequestBar({ id, action, issue, pull_request, reason, undo_until, undo_ms }) {
  const text = PULL_REQUEST_TEXTS[action](issue ?? pull_request);
  return {
    id, text: reason === null ? text : `Not applied. ${text}: ${reason}`, wraps: true, reason, until: undo_until, time: undo_ms,
  };
}

const canUndoOrSend = ({ state }) => state === "waiting" || state === "not_applied";

// Sending an answer again starts a new undo time, and so a new bar.
function barKey({ id, until }) {
  return `undo-${id}-${until}`;
}

function failed(title) {
  return (error) => notify({ title, body: error.message, level: "error" });
}

// Takes back what a bar offers to. The Inbox page then shows the thread that a reminder was on.
async function takeBack({ id, reminded }) {
  try {
    await undo(id);
    if (reminded) setShared("inbox.reminder_undone", { thread: reminded, at: Date.now() });
  } catch (error) {
    failed("Could not undo")(error);
  }
}

function button(id, text) {
  return div().id(id).flex_none().px(10).py(5).cursor_pointer().font_semibold().child(text);
}

function yellow(t, id, text) {
  return button(id, text).bg(t.yellow).text_color("#1a1a18");
}

export default class Undo extends View {
  init() {
    // The width of each bar, and which bars have started to drain.
    this.widths = {};
    this.drains = {};
  }

  // A transition animates a change, so a bar is first drawn with the time that is left and then drains to nothing.
  drain(t, { until, time }, bar, cx) {
    const width = this.widths[bar];
    if (!width) return [];
    const left = Math.max(0, Math.min(time, until - Date.now()));
    if (this.drains[bar] === undefined) {
      this.drains[bar] = "full";
      cx.spawn(async (acx) => {
        await acx.sleep(16);
        this.drains[bar] = "empty";
        acx.notify();
      });
    }
    return [
      div()
        .id(`${bar}-drain`)
        .absolute()
        .left(0)
        .bottom(0)
        .h(3)
        .w(this.drains[bar] === "full" && time > 0 ? (width * left) / time : 0)
        .bg(t.yellow)
        .transition("width", { duration: left, easing: "linear" }),
    ];
  }

  bar(t, entry, cx) {
    const bar = barKey(entry);
    const { id, reason } = entry;
    const lost = reason !== null;
    const text = div().min_w(0).when(!entry.wraps, (el) => el.truncate()).child(entry.text);
    return h_flex()
      .id(bar)
      .relative()
      .max_w_full()
      .items_center()
      .justify_between()
      .gap(14)
      .pt(9)
      .pr(10)
      .pb(12)
      .pl(16)
      .bg(t.solid)
      .text_color(t.solid_foreground)
      .text_size(15)
      .line_height(1.4)
      .on_size_change(({ width }, cx) => {
        const logical = width / (settings().zoom || 1);
        if (this.widths[bar] === logical) return;
        this.widths[bar] = logical;
        cx.notify();
      })
      .child(lost && !entry.wraps ? text.id(`${bar}-text`).tooltip(reason) : text)
      .when(!lost, (el) =>
        el
          .child(yellow(t, `${bar}-undo`, "Undo").on_click(() => takeBack(entry)))
          .children(this.drain(t, entry, bar, cx)),
      )
      .when(lost, (el) =>
        el.child(
          h_flex()
            .flex_none()
            .gap(6)
            .child(
              yellow(t, `${bar}-send`, "Send again").on_click(() =>
                sendAgain(id).catch(failed("Could not send again")),
              ),
            )
            .child(
              button(`${bar}-discard`, "Discard").on_click(() => undo(id).catch(failed("Could not discard"))),
            ),
        ),
      );
  }

  render(cx) {
    const read = waitingAnswers();
    const state = daemon();
    const ofArchons = archons();
    const ofIssues = issueChanges();
    const ofPullRequests = pullRequestChanges();
    const factory = workForOperator();
    // A pin has no bar, as on a thread.
    const dismissed = factory.work.filter(({ undo }) => undo?.action === "dismiss" && undo.undo_until > Date.now());
    const bars = [
      ...(read.running ? read.answers.filter(shown).map(answerBar) : []),
      ...(factory.running ? dismissed.map(({ title, undo }) => answerBar({ ...undo, title })) : []),
      ...(state.running && state.change ? [daemonBar(state)] : []),
      ...(ofArchons.running ? ofArchons.changes.map(archonBar) : []),
      ...(ofIssues.running ? ofIssues.changes.map(issueBar) : []),
      ...(ofPullRequests.running ? ofPullRequests.changes.filter(canUndoOrSend).map(pullRequestBar) : []),
    ];
    const drawn = new Set(bars.map(barKey));
    for (const kept of [this.widths, this.drains])
      for (const bar of Object.keys(kept)) if (!drawn.has(bar)) delete kept[bar];
    if (!bars.length) return div();
    const t = theme();
    // The column is as wide as its longest bar, and stretches the others to match.
    return v_flex()
      .id("undo")
      .max_w_full()
      .gap(6)
      .px(4)
      .pb(10)
      .children(bars.map((entry) => this.bar(t, entry, cx)));
  }
}
