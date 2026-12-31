// The list of agents that opens over the reply field after an `@`.
import { div } from "gpui-kit";
import { h_flex, Popup, ScrollHandle, v_flex } from "gpui-base";
import { settings } from "herdr";
import { firstPick, matching, typedAt, withName } from "./mentions.js";

const WIDTH = 420;
const GAP = 4;
const EDGE = 8;
const ROLES = { aeon: "aeon", agent: "servitor", archon: "archon" };
const CHOOSE = "inbox_choose_name";
const CONTEXT = "InboxNames";

export class Picker {
  constructor() {
    this.scroll = ScrollHandle.new();
    this.field = null;
    this.names = [];
    this.project = null;
    this.picked = null;
    this.typed = null;
    this.rows = [];
  }

  // The window moves the keyboard on Tab before the page gets the key, so the open list binds it closer to the field.
  listen(cx) {
    cx.bind_keys([{ keystroke: "tab", action: CHOOSE, context: CONTEXT }]);
  }

  // Shows the names that match what is typed in `field`, and picks the first again. Returns whether that changes what is
  // drawn, because a redraw of the page for each letter of a reply is slow.
  open(field) {
    const wasOpen = this.rows.length > 0;
    this.field = field;
    this.match();
    this.pick(this.first);
    return wasOpen || this.rows.length > 0;
  }

  close() {
    this.field = null;
    this.match();
  }

  // Lists `names`, and keeps what is picked while it still matches.
  list(names, project) {
    const wasOpen = this.rows.length > 0;
    this.names = names;
    this.project = project;
    this.match();
    if (!wasOpen || (this.picked && this.at < 0)) this.pick(this.first);
  }

  match() {
    this.typed = this.field && typedAt(this.field.value(), this.field.selected_range().end);
    this.rows = this.typed === null ? [] : matching(this.names, this.typed, this.project);
  }

  get first() {
    return firstPick(this.rows, this.typed);
  }

  // The place of the picked name, or -1 when none is picked.
  get at() {
    return this.rows.findIndex(({ name }) => name === this.picked);
  }

  pick(index) {
    this.picked = this.rows[index]?.name ?? null;
    if (this.picked) this.scroll.scroll_to_item(index);
  }

  step(by) {
    const count = this.rows.length;
    const from = this.at < 0 && by < 0 ? 0 : this.at;
    this.pick((from + by + count) % count);
  }

  // Writes the name of `row`, or else the picked one, in the field. Returns whether it did.
  choose(row = this.rows[this.at]) {
    const field = this.field;
    // Moving the caret changes no text, so the caret may have left the name since the list was drawn.
    if (!row || typedAt(field.value(), field.selected_range().end) === null) return false;
    const { text, caret } = withName(field.value(), field.selected_range().end, row.name);
    this.close();
    field.set_value(text);
    field.set_selected_range({ start: caret, end: caret });
    field.focus();
    return true;
  }

  // Does what `key` does in the open list. Returns whether it did.
  key(key) {
    const act = { down: () => this.step(1), up: () => this.step(-1), escape: () => this.close() }[key];
    if (!act || !this.rows.length) return false;
    act();
    return true;
  }

  // Puts the list over `box`, which holds the reply field `field`, while a name can be chosen for it.
  over(t, box, mark, field) {
    const { at } = this;
    const rows = this.field === field ? this.rows : [];
    const { width, height } = globalThis.window.viewport_size();
    const zoom = settings().zoom || 1;
    const popup = Popup.new("inbox-names-anchor", box).anchor("bottom_left").w_full();
    const holder = div().id("inbox-names-field").flex_1().min_w(0);
    if (!rows.length) return holder.child(popup);
    const list = v_flex().id("inbox-names").role("list_box").accessibility_label("Agents")
      .w(Math.min(WIDTH, width / zoom - 2 * EDGE)).max_h(Math.round((height / zoom) * 0.6))
      .overflow_y_scroll().track_scroll(this.scroll)
      .p(4).bg(t.background).text_color(t.foreground).border(2).border_color(t.solid)
      .children(rows.map((row, index) => this.row(t, row, index === at, mark)));
    // A Popup takes neither a key context nor an action, so the element around it does.
    return holder.key_context(CONTEXT)
      .on_action(CHOOSE, (_event, cx) => { if (this.choose()) cx.notify(); })
      .child(popup.content(div().pb(GAP).on_scroll_wheel((_event, cx) => cx.stop_propagation()).child(list)));
  }

  row(t, row, picked, mark) {
    return h_flex().id(`inbox-name-${row.name}`).role("list_box_option").aria_selected(picked).w_full().flex_none()
      .items_center().gap(10).px(10).py(6).cursor_pointer()
      .when(picked, (el) => el.bg(t.solid).text_color(t.solid_foreground).aria_active_descendant())
      .when(!picked, (el) => el.hover((s) => s.bg(t.selection)))
      .on_mouse_down("left", (_event, cx) => { cx.stop_propagation(); this.choose(row); cx.notify(); })
      .child(mark(t, ROLES[row.kind]))
      .child(div().flex_none().font_semibold().child(row.name))
      .child(div().flex_1().min_w(0).truncate().when(picked, (el) => el.opacity(0.8))
        .when(!picked, (el) => el.text_color(t.muted)).child(row.about));
  }
}
