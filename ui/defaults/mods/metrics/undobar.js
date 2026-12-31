// The bar that takes back the last change of a dashboard, with the time left to do so. It looks like the `undo` mod's.
import { div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { settings } from "herdr";

const UNDO_TIME = 8000;
// From the bottom of the page, as far as the bars of the `undo` mod are from that of the window.
const BOTTOM = 22;
const GAP = 6;
const LEAST_WIDTH = 240;

export class UndoBar {
  constructor(page) {
    this.page = page;
    // The change that can be taken back: its text, and `undo(cx)`.
    this.last = null;
    this.shown = 0;
    this.height = 0;
  }

  // The height that the bars of the `undo` mod leave free, so that they stand above this one.
  get clearance() {
    return this.last ? this.height + GAP : 0;
  }

  // Shows `text` until its time ends or another change takes its place.
  show(text, undo, cx) {
    const last = { id: ++this.shown, text, undo, width: 0, line: null };
    this.last = last;
    cx.notify();
    cx.spawn(async cx => {
      await cx.sleep(UNDO_TIME);
      this.hide(last, cx);
    });
  }

  hide(last, cx) {
    if (this.last !== last) return;
    this.last = null;
    this.page.clearFloats();
    cx.notify();
  }

  measure({ width, height }, last, cx) {
    const zoom = settings().zoom || 1;
    this.height = height / zoom;
    this.page.clearFloats();
    if (last.width) return;
    last.width = width / zoom;
    cx.notify();
  }

  // A transition animates a change of the element with its `id`, so the line is drawn full once and then drains to nothing.
  // The wait starts in the draw of the full line: a wait from before it can end first, and then nothing changes.
  line(last, cx) {
    if (last.line === null) {
      last.line = "full";
      cx.spawn(async cx => {
        await cx.sleep(16);
        last.line = "empty";
        cx.notify();
      });
    }
    return div().id(`metrics-undo-drain-${last.id}`).absolute().left(0).bottom(0).h(3).w(last.line === "full" ? last.width : 0).bg(this.page.t.yellow)
      .transition("width", { duration: UNDO_TIME, easing: "linear" });
  }

  draw(cx) {
    const { last } = this;
    if (!last) return [];
    const { t } = this.page;
    const { left, width } = this.page.middle(LEAST_WIDTH);
    const undo = div().id("metrics-undo").role("button").tab_index(0).flex_none().px(10).py(5).cursor_pointer().font_semibold().bg(t.yellow).text_color("#1a1a18")
      .on_click((_event, cx) => { this.hide(last, cx); last.undo(cx); }).child("Undo");
    const bar = h_flex().id("metrics-undo-bar").role("status").relative().max_w_full().items_center().gap(14).pt(9).pr(10).pb(12).pl(16)
      .bg(t.solid).text_color(t.solid_foreground).text_size(15).line_height(1.4).on_size_change((size, cx) => this.measure(size, last, cx))
      .child(div().min_w(0).truncate().child(last.text)).child(undo)
      .when(last.width > 0, el => el.child(this.line(last, cx)));
    return [h_flex().absolute().left(left).w(width).bottom(BOTTOM).px(16).justify_center().child(bar)];
  }
}
