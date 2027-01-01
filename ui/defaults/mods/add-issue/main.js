// The dialog that adds an issue to the queue: the open issues that the queue does not list, found by title or number.
// It stays open after an addition. The Queue of Home and the command palette open it.
import { View, div } from "gpui-kit";
import { h_flex, Input, InputState, ScrollHandle, v_flex } from "gpui-base";
import { addToQueue, issuesOutsideQueue, work } from "egregore";
import { checking, closeOverlay, notify, props, theme } from "herdr";
import { keyWriter, projectNames } from "./keys.js";

const LIST_HEIGHT = 520;
const ADDING = 0.45;

export default class AddIssue extends View {
  init(_props, cx) {
    this.found = [];
    this.at = 0;
    this.error = null;
    this.hasRead = false;
    // The issues whose addition the daemon has not answered. It asks their tracker first.
    this.adding = new Set();
    this.handle = cx.focus_handle();
    this.scroll = ScrollHandle.new();
    if (checking()) return;
    this.input = InputState.new({ placeholder: "Title or number" });
    this.input.on("change", (_event, cx) => { this.at = 0; this.scroll.scroll_to_item(0); this.search(cx); });
    this.input.on("submit", (_event, cx) => this.add(this.found[this.at], cx));
    this.input.focus();
    this.search(cx);
  }

  // Lists what the typed text finds. Only the answer to the last search counts, whatever order they come in.
  search(cx) {
    const asked = (this.asked = {});
    cx.spawn(async (cx) => {
      let found = [], error = null;
      try {
        found = await issuesOutsideQueue(this.input.value());
      } catch (reason) {
        error = reason.message;
      }
      if (this.asked !== asked) return;
      Object.assign(this, { found, error, hasRead: true, at: Math.min(this.at, Math.max(0, found.length - 1)) });
      cx.notify();
    });
  }

  add(issue, cx) {
    if (!issue || this.adding.has(issue.id)) return;
    this.adding.add(issue.id);
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        await addToQueue(issue.id);
      } catch (error) {
        notify({ title: `Could not add ${issue.issue}`, body: error.message, level: "error" });
      }
      this.adding.delete(issue.id);
      this.search(cx);
      cx.notify();
    });
  }

  key(event, cx) {
    const count = Math.max(1, this.found.length);
    if (event.key === "escape") closeOverlay(props().overlay);
    else if (event.key === "down") { this.at = (this.at + 1) % count; this.scroll.scroll_to_item(this.at); }
    else if (event.key === "up") { this.at = (this.at + count - 1) % count; this.scroll.scroll_to_item(this.at); }
    else return;
    cx.stop_propagation();
    cx.notify();
  }

  row(t, issue, index, keyOf) {
    return h_flex().id(`add-${issue.id}`).w_full().flex_none().items_baseline().gap(10).px(14).py(8).cursor_pointer()
      .role("list_box_option").aria_selected(index === this.at)
      .when(index === this.at, (el) => el.bg(t.raised))
      .when(this.adding.has(issue.id), (el) => el.opacity(ADDING))
      .hover((s) => s.bg(t.raised))
      .on_click((_event, cx) => { this.at = index; this.add(issue, cx); })
      .child(div().flex_1().min_w(0).child(issue.title))
      .child(div().flex_none().text_color(t.muted).child(keyOf(issue)))
      .child(div().flex_none().text_color(t.muted).child("Add"));
  }

  list(t) {
    if (this.error) return [div().id("add-error").px(14).py(22).text_color(t.red_text).child(this.error)];
    if (this.hasRead && !this.found.length) return [div().id("add-empty").px(14).py(22).text_color(t.muted).child("No match.")];
    const keyOf = keyWriter(projectNames([...work().issues, ...this.found]));
    return this.found.map((issue, index) => this.row(t, issue, index, keyOf));
  }

  render() {
    const t = theme();
    return v_flex().id("add-issue").track_focus(this.handle).w_full().min_h(0).bg(t.popover).text_color(t.foreground)
      .text_size(15).line_height(1.4)
      .on_key_down((event, cx) => this.key(event, cx))
      .child(div().flex_none().px(14).pt(14).text_size(18).font_semibold().child("Add an issue to the queue"))
      .child(div().flex_none().p(14).child(h_flex().h(36).px(8).items_center().bg(t.raised).border_2().border_color(t.ring)
        .when(Boolean(this.input), (el) => el.child(Input.new(this.input).flex_1().h_full().accessibility_label("Search")))))
      .child(v_flex().id("add-list").role("list_box").w_full().flex_shrink(1).min_h(0).max_h(LIST_HEIGHT).overflow_y_scroll().track_scroll(this.scroll).children(this.list(t)));
  }
}
