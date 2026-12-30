// The bar that takes back the last change of a dashboard, with the time left to do so. It looks like the `undo` mod's.
import { div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { settings } from "herdr";

const UNDO_TIME = 8000;

export class UndoBar {
  constructor(page) {
    this.page = page;
    // The change that can be taken back: its text, and `undo(cx)`.
    this.last = null;
    this.height = 0;
  }

  // Shows `text` until its time ends or another change takes its place.
  show(text, undo, cx) {
    const last = { text, undo, width: 0, isDraining: false };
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
    // A transition animates a change, so the line is first drawn full and then drains to nothing.
    cx.spawn(async cx => {
      await cx.sleep(16);
      last.isDraining = true;
      cx.notify();
    });
  }

  draw() {
    const { last } = this;
    if (!last) return [];
    const { t } = this.page;
    const undo = div().id("metrics-undo").role("button").tab_index(0).flex_none().px(10).py(5).cursor_pointer().font_semibold().bg(t.yellow).text_color("#1a1a18")
      .on_click((_event, cx) => { this.hide(last, cx); last.undo(cx); }).child("Undo");
    const bar = h_flex().id("metrics-undo-bar").role("status").relative().max_w_full().items_center().gap(14).pt(9).pr(10).pb(12).pl(16)
      .bg(t.solid).text_color(t.solid_foreground).text_size(15).line_height(1.4).on_size_change((size, cx) => this.measure(size, last, cx))
      .child(div().min_w(0).truncate().child(last.text)).child(undo)
      .when(last.width > 0, el => el.child(div().absolute().left(0).bottom(0).h(3).w(last.isDraining ? 0 : last.width).bg(t.yellow)
        .transition("width", { duration: UNDO_TIME, easing: "linear" })));
    return [h_flex().absolute().left(0).right(0).bottom(10).px(20).justify_center().child(bar)];
  }
}
