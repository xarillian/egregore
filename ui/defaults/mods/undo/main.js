// The undo bar: one for each reply, answer, or dismissal that egregore's daemon holds, with the time left to undo it.
// An answer that was not applied stays until it is sent again or discarded. A layout floats it with "frame": "none".

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { notify, settings, theme } from "herdr";
import { sendAgain, undo, waitingAnswers } from "egregore";

const VERBS = { approve: "Approve", refuse: "Refuse", revise: "Revise", ack: "Acknowledge", dismiss: "Dismiss" };

function shown(row) {
  return row.action === "reply" || row.action === "choice" || row.action in VERBS;
}

function label(row) {
  if (row.action === "reply") return row.state === "not_applied" ? `Reply: ${row.title}` : "Sending reply";
  return `${row.action === "choice" ? row.choice : VERBS[row.action]}: ${row.title}`;
}

// Sending an answer again starts a new undo time, and so a new bar.
function barId(row) {
  return `undo-${row.id}-${row.undo_until}`;
}

function failed(title) {
  return (error) => notify({ title, body: error.message, level: "error" });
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
  drain(t, row, bar, cx) {
    const width = this.widths[bar];
    if (!width) return [];
    const left = Math.max(0, Math.min(row.undo_ms, row.undo_until - Date.now()));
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
        .w(this.drains[bar] === "full" ? (width * left) / row.undo_ms : 0)
        .bg(t.yellow)
        .transition("width", { duration: left, easing: "linear" }),
    ];
  }

  bar(t, row, cx) {
    const bar = barId(row);
    const lost = row.state === "not_applied";
    const text = div().min_w(0).truncate().child(lost ? `Not applied. ${label(row)}` : label(row));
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
      .child(lost ? text.id(`${bar}-text`).tooltip(row.reason) : text)
      .when(!lost, (el) =>
        el
          .child(yellow(t, `${bar}-undo`, "Undo").on_click(() => undo(row.id).catch(failed("Could not undo"))))
          .children(this.drain(t, row, bar, cx)),
      )
      .when(lost, (el) =>
        el.child(
          h_flex()
            .flex_none()
            .gap(6)
            .child(
              yellow(t, `${bar}-send`, "Send again").on_click(() =>
                sendAgain(row.id).catch(failed("Could not send again")),
              ),
            )
            .child(
              button(`${bar}-discard`, "Discard").on_click(() => undo(row.id).catch(failed("Could not discard"))),
            ),
        ),
      );
  }

  render(cx) {
    const read = waitingAnswers();
    const rows = read.running ? read.answers.filter(shown) : [];
    const bars = new Set(rows.map(barId));
    for (const kept of [this.widths, this.drains])
      for (const bar of Object.keys(kept)) if (!bars.has(bar)) delete kept[bar];
    if (!rows.length) return div();
    const t = theme();
    // The column is as wide as its longest bar, and stretches the others to match.
    return v_flex()
      .id("undo")
      .max_w_full()
      .gap(6)
      .px(4)
      .pb(10)
      .children(rows.map((row) => this.bar(t, row, cx)));
  }
}
