// Draws the reminders of the Inbox: the menu that sets one, and the list of those that stand.
import { div } from "gpui-kit";
import { Popup, v_flex, h_flex } from "gpui-base";
import { iconButton, pressable, textButton } from "./item.js";
import { returnTime } from "./items.js";

const TIMES = [
  ["in_an_hour", "In an hour"],
  ["tomorrow_morning", "Tomorrow morning"],
  ["when_something_changes", "When something changes"],
];
const GAP = 4;

// The menu of the thread with this id. The first entry takes the keyboard.
export class RemindMenu {
  constructor(thread, cx) {
    this.thread = thread;
    this.entries = TIMES.map(() => cx.focus_handle());
    this.focus();
  }

  focus() {
    this.entries[0].focus();
  }

  // Moves the keyboard to the next entry, or from the last one to the first.
  move(direction) {
    const at = this.entries.findIndex((entry) => entry.is_focused());
    this.entries[(at + direction + TIMES.length) % TIMES.length].focus();
  }

  release() {
    for (const entry of this.entries) entry.release();
  }
}

function menuList(t, thread, menu, page) {
  const entries = TIMES.map(([when, label], index) =>
    pressable(t, `remind-${when}`, page.state, (cx) => page.remind(thread, when, cx))
      .track_focus(menu.entries[index]).role("menu_item")
      .w_full().border(0).px(12).py(8).hover((s) => s.bg(t.raised)).focus((s) => s.bg(t.raised))
      .child(div().w_full().child(label)));
  const list = v_flex().id("remind-menu").role("menu").min_w(210).max_w(320).bg(t.background).border(2).border_color(t.solid)
    .text_color(t.foreground).text_size(15).line_height(1.4)
    .on_mouse_down_out((_event, cx) => page.pressOutsideMenu(cx))
    .on_key_down((event, cx) => page.menuKey(event, cx))
    .children(entries);
  // The gap to the button, on whichever side of it the menu has room.
  return div().py(GAP).child(list);
}

export function remindButton(t, thread, page) {
  const menu = page.menu?.thread === thread.id ? page.menu : null;
  const button = iconButton(t, `remind-${thread.id}`, { icon: "clock", label: "Remind me", state: page.state },
    (cx) => page.toggleMenu(thread, cx))
    .when(page.destination === thread.id, (el) => el.track_focus(page.remindFocus))
    .on_hover((hovered) => { page.overRemindButton = hovered; });
  return Popup.new(`remind-popup-${thread.id}`, button).flex_none()
    .when(Boolean(menu), (el) => el.content(menuList(t, thread, menu, page)));
}

function reminderRow(t, thread, page) {
  return v_flex().id(`reminder-${thread.id}`).w_full().gap(4).py(8).border_b(1).border_color(t.border)
    .child(div().w_full().child(thread.title))
    .child(h_flex().w_full().items_center().justify_between().gap(14)
      .child(div().flex_1().min_w(0).text_color(t.muted).child(returnTime(thread.reminder, page.now)))
      .child(textButton(t, `show-now-${thread.id}`, { label: "Show now", state: page.state }, (cx) => page.showNow(thread, cx))));
}

export function reminderSection(t, threads, page) {
  if (!threads.length) return [];
  return [v_flex().id("reminders").w_full().px(20)
    .child(div().pt(18).pb(6).text_size(16).font_semibold().child("Reminders"))
    .children(threads.map((thread) => reminderRow(t, thread, page)))];
}
