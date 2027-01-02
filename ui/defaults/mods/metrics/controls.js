// The controls of the page.
import { div, svg } from "gpui-kit";
import { Popup, h_flex, v_flex } from "gpui-base";
import { settings } from "herdr";

export const icon = (name, size = 18) => svg(`mods/metrics/${name}.svg`).size(size).flex_none();
export const mono = () => settings().font_family ?? "JetBrains Mono";

export class Controls {
  constructor(page) {
    this.page = page;
    // The menu that is open: its id, its options, and the one that the arrow keys are on.
    this.menu = null;
  }

  press(id, act, { title, label, isOff } = {}) {
    const el = div().id(id).role("button").flex_none().whitespace_nowrap().when(title !== undefined, el => el.tooltip(title));
    if (label || title) el.accessibility_label(label ?? title);
    if (isOff) return el.opacity(0.45);
    // Always declare the style: an element that gets one while it has the keyboard loses the keyboard.
    return el.tab_index(0).cursor_pointer().focus(s => this.page.byKeyboard ? s.bg(this.page.t.ring) : s)
      .on_click((_event, cx) => act(cx));
  }

  button(id, label, act, more = {}) {
    const { t } = this.page;
    return this.press(id, act, more).px(10).py(5).bg(t.raised).when(!more.isOff, el => el.hover(s => s.bg(t.selection))).child(label);
  }

  main(id, label, act, more = {}) {
    const { t } = this.page;
    return this.press(id, act, more).px(10).py(5).bg(t.solid).text_color(t.solid_foreground).font_semibold()
      .when(!more.isOff, el => el.hover(s => s.opacity(0.86))).child(label);
  }

  // One of several choices, side by side.
  choice(id, label, isOn, act) {
    const { t } = this.page;
    return this.press(id, act).px(10).py(5).text_center().aria_selected(isOn).bg(isOn ? t.solid : t.raised)
      .when(isOn, el => el.text_color(t.solid_foreground)).when(!isOn, el => el.hover(s => s.bg(t.selection))).child(label);
  }

  iconButton(id, name, title, act, { isOn = false } = {}) {
    const { t } = this.page;
    return this.press(id, act, { title }).p(5).when(isOn, el => el.bg(t.solid).text_color(t.solid_foreground).aria_selected(true))
      .when(!isOn, el => el.hover(s => s.bg(t.selection))).child(icon(name));
  }

  check(id, label, isOn, act) {
    const { t } = this.page;
    const box = div().size(16).flex_none().flex().items_center().justify_center().border_1().border_color(isOn ? t.solid : t.muted)
      .when(isOn, el => el.bg(t.solid).text_color(t.solid_foreground).child(icon("check", 14)));
    return this.press(id, act, { label }).role("check_box").aria_selected(isOn).flex().items_center().gap(8).child(box).child(label);
  }

  // A menu of `options`, each `[value, label]`.
  select(id, label, options, value, choose) {
    const { t } = this.page;
    const isOpen = this.menu?.id === id;
    const open = cx => {
      this.menu = { id, options, choose, at: Math.max(0, options.findIndex(([option]) => option === value)) };
      this.page.menuFocus.focus();
      cx.notify();
    };
    const trigger = this.press(id, () => {}, { label }).role("combo_box").px(8).py(6).gap(6).flex().items_center().bg(t.raised)
      .hover(s => s.bg(t.selection))
      .on_mouse_down("left", (_event, cx) => {
        // The press closed the open menu already.
        if (this.closed?.id !== id || Date.now() - this.closed.at > 300) open(cx);
      })
      .on_key_down((event, cx) => {
        if (isOpen || !["enter", "space", "down"].includes(event.key)) return;
        cx.stop_propagation();
        open(cx);
      })
      .child(div().flex_1().min_w(0).truncate().child(options.find(([option]) => option === value)?.[1] ?? String(value ?? ""))).child(icon("down", 14));
    return Popup.new(`${id}-menu`, trigger).when(isOpen, el => el.content(this.options(id, options, value)));
  }

  options(id, options, value) {
    const { t, menuFocus, menuScroll } = this.page;
    return v_flex().id("metrics-options").role("list_box").track_focus(menuFocus).on_key_down((event, cx) => this.key(event, cx))
      .on_mouse_down_out((_event, cx) => { this.close(); cx.notify(); })
      .track_scroll(menuScroll).overflow_y_scroll().min_w(140).max_h(360).border_1().border_color(t.border).bg(t.background).text_color(t.foreground)
      .children(options.map(([option, label], i) => div().id(`${id}-option-${i}`).role("list_box_option").flex_none().px(12).py(5).cursor_pointer()
        .bg(i === this.menu.at ? t.selected : t.background).hover(s => s.bg(t.hover)).when(option === value, el => el.font_semibold())
        .aria_selected(option === value).on_click((_event, cx) => this.pick(i, cx)).child(label)));
  }

  close() {
    this.closed = { id: this.menu?.id, at: Date.now() };
    this.menu = null;
  }

  pick(at, cx) {
    const { options, choose } = this.menu;
    this.menu = null;
    this.page.handle.focus();
    choose(options[at][0], cx);
  }

  key(event, cx) {
    if (!this.menu) return;
    const count = this.menu.options.length;
    const step = by => {
      this.menu.at = (this.menu.at + by + count) % count;
      this.page.menuScroll.scroll_to_item(this.menu.at);
    };
    const act = { down: () => step(1), up: () => step(-1), enter: () => this.pick(this.menu.at, cx), escape: () => { this.close(); this.page.handle.focus(); } }[event.key];
    if (!act) return;
    act();
    cx.stop_propagation();
    cx.notify();
  }

  field(label, control) {
    return v_flex().w_full().gap(4).child(div().text_size(14).text_color(this.page.t.muted).child(label)).child(control);
  }

  buttons(children) {
    return h_flex().w_full().flex_wrap().items_center().gap(6).children(children);
  }
}
