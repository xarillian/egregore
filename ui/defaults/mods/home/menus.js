// The menus over the queue, and the View panel.
import { div, svg } from "gpui-kit";
import { h_flex, Popup, ScrollHandle, v_flex } from "gpui-base";
import { pressable } from "./item.js";

const REOPENS = 300;

// A button of one icon. `isOn` marks the one whose panel or menu is open.
export function iconButton(t, id, { icon, label, isOn = false, fill = t.raised }, press) {
  return pressable(t, id, "enabled", press).px(7).py(6).line_height(1)
    .tooltip(label).accessibility_label(label)
    .bg(isOn ? t.solid : fill).text_color(isOn ? t.solid_foreground : t.foreground)
    .when(!isOn, (el) => el.hover((s) => s.bg(t.hover)))
    .child(svg(`mods/home/${icon}.svg`).size(18).flex_none());
}

// The menu that is open, if any. One page has one, and it holds the keyboard while it is open.
export class Menu {
  // `leave` gives the keyboard back to the page.
  constructor(cx, leave) {
    this.handle = cx.focus_handle();
    this.leave = leave;
    this.scroll = ScrollHandle.new();
    this.shown = null;
    // The menu that a press outside it closed last. That press may be on its own button.
    this.closed = { id: null, at: 0 };
  }

  // `choose` gets the id of the picked option.
  open(menu, cx) {
    const at = menu.options.findIndex(({ id }) => id === menu.picked);
    this.shown = { ...menu, at: Math.max(0, at) };
    cx.spawn(async (cx) => {
      // The press gives the keyboard to its button after this handler.
      await cx.sleep(0);
      this.handle.focus();
    });
  }

  close() {
    this.shown = null;
  }

  pressOutside(cx) {
    this.closed = { id: this.shown?.id, at: Date.now() };
    this.close();
    cx.notify();
  }

  pick({ id }, cx) {
    const { choose } = this.shown;
    this.close();
    this.leave();
    choose(id, cx);
  }

  step(by) {
    const { options, at } = this.shown;
    this.shown.at = (at + by + options.length) % options.length;
    this.scroll.scroll_to_item(this.shown.at);
  }

  key(event, cx) {
    const act = {
      down: () => this.step(1),
      up: () => this.step(-1),
      enter: () => this.pick(this.shown.options[this.shown.at], cx),
      escape: () => { this.close(); this.leave(); },
    }[event.key];
    if (!act || !this.shown) return;
    cx.stop_propagation();
    act();
    cx.notify();
  }

  // Draws `trigger` with the menu under it. `menu` has its `id`, its `options`, the `picked` one, and `choose`. The options
  // of a menu without `picked` are actions, and no choice stands.
  under(t, trigger, menu, anchor) {
    const isOpen = this.shown?.id === menu.id;
    const open = (cx) => {
      if (this.closed.id === menu.id && Date.now() - this.closed.at < REOPENS) return;
      this.open(menu, cx);
      cx.notify();
    };
    const pressed = trigger
      .on_mouse_down("left", (_event, cx) => open(cx))
      .on_key_down((event, cx) => {
        if (isOpen || !["enter", "space", "down"].includes(event.key)) return;
        cx.stop_propagation();
        open(cx);
      });
    return Popup.new(`${menu.id}-popup`, pressed).anchor(anchor).when(isOpen, (el) => el.content(this.list(t)));
  }

  list(t) {
    const { id, options, picked, at } = this.shown;
    const role = picked === undefined ? "menu_item" : "menu_item_radio";
    const row = (option, index) => {
      const isPicked = option.id === picked;
      return div().id(`${id}-${option.id}`).role(role).when(picked !== undefined, (el) => el.aria_selected(isPicked)).flex_none().px(12).py(8).cursor_pointer()
        .when(isPicked, (el) => el.bg(t.solid).text_color(t.solid_foreground))
        .when(!isPicked, (el) => el.hover((s) => s.bg(t.raised)).when(index === at, (el) => el.bg(t.raised)))
        .when(isPicked && index === at, (el) => el.underline())
        .on_click((_event, cx) => { this.pick(option, cx); cx.notify(); })
        .child(option.name);
    };
    return div().pt(4).child(v_flex().id(`${id}-menu`).role("menu").track_focus(this.handle)
      .on_key_down((event, cx) => this.key(event, cx))
      .on_mouse_down_out((_event, cx) => this.pressOutside(cx))
      .min_w(210).max_w(320).max_h(480).track_scroll(this.scroll).overflow_y_scroll().border(2).border_color(t.solid).bg(t.popover).text_color(t.foreground)
      .children(options.map(row)));
  }
}

// Tells assistive technology whether `button` is on. A Button does not take `aria_selected` itself.
export const choice = (role, isOn, button) => div().flex_none().role(role).aria_selected(isOn).child(button);

// A small button that is filled while it is on.
export const flag = (t, role, isOn, button) => choice(role, isOn, button.px(6).py(1).text_size(14)
  .bg(isOn ? t.solid : t.background).text_color(isOn ? t.solid_foreground : t.foreground)
  .when(!isOn, (el) => el.hover((s) => s.bg(t.hover))));

export function viewPanel(t, { labels, number }, toggle) {
  const part = (id, name, isOn) => flag(t, "switch", isOn, pressable(t, `queue-view-${id}`, "enabled", (cx) => toggle(id, cx)).child(name));
  return h_flex().id("queue-view-panel").mx(14).mb(10).px(12).py(10).items_center().gap(4).bg(t.raised)
    .child(div().w(80).flex_none().text_color(t.muted).child("Show"))
    .child(part("labels", "Labels", labels))
    .child(part("number", "Number", number));
}
