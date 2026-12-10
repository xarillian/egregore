// The panes' look, read from the Herdr theme and settings on every render so a theme change restyles them at once.

import { div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { theme, settings } from "herdr";

export function look() {
  const s = settings() ?? {};
  return { t: theme(), font: s.font_family ?? s.font, size: Number(s.font_size) || 13 };
}

export function caption(text, l) {
  return div().text_size(l.size - 1).text_color(l.t.muted).child(text);
}

export function section(label, body, l) {
  return v_flex().gap(2).child(caption(label, l)).child(body);
}

// Draws a card as a hairline slab. Each further card waiting behind it adds a plate, so a stack shows its layers.
export function slab(id, l, behind = 0) {
  const face = v_flex().id(id).gap(11).p(13).rounded(6).bg(l.t.background).border_1().border_color(l.t.border);
  if (!behind) return { face, frame: (el) => el };
  const plates = Math.min(behind, 3);
  return {
    face: face.mr(plates * 5),
    frame: (el) => div().relative().pb(plates * 6)
      .children(Array.from({ length: plates }, (_, i) => plates - i).map((n) =>
        div().absolute().top(n * 6).bottom(0).left(n * 5).right((plates - n) * 5)
          .rounded(6).bg(l.t.background).border_1().border_color(inner(l))))
      .child(el),
  };
}

export function inner(l) {
  return l.t.input ?? l.t.raised;
}

// Marks the pane's one focus with the accent; every other mark is an outline.
export function dot(l, focus) {
  const mark = div().flex_none().size(7).rounded(4);
  return focus ? mark.bg(l.t.accent) : mark.border_1().border_color(l.t.border);
}

export function row() {
  return h_flex().gap(16).items_center().flex_wrap();
}

// Draws a ruler with one tick a minute and the tracker at `done` (0..1) of the way along.
export function ruler(minutes, done, l) {
  const ticks = Array.from({ length: minutes + 1 }, (_, i) =>
    div().w(1).h(i % 5 === 0 ? 9 : 5).bg(i % 5 === 0 ? l.t.border : inner(l)));
  const at = Math.min(1, Math.max(0, done));
  return div().relative().h(12).w_full()
    .child(div().absolute().left(0).right(0).bottom(0).h(1).bg(l.t.border))
    .child(h_flex().absolute().left(0).right(0).bottom(0).items_end().justify_between().children(ticks))
    .child(h_flex().absolute().left(0).right(0).bottom(-3).items_center()
      .child(div().flex_grow(at).h(1))
      .child(dot(l, true))
      .child(div().flex_grow(1 - at).h(1)));
}

export function link(id, text, l, onClick) {
  return div().id(id).flex_none().text_size(l.size - 1).text_color(l.t.foreground).underline()
    .cursor_pointer().hover((s) => s.text_color(l.t.accent))
    .on_click((_e, cx) => onClick(cx))
    .child(text);
}

export function button(id, text, l, onClick, { primary = false, busy = false } = {}) {
  const { t } = l;
  return div().id(id).flex_none().px(12).py(5).rounded(6).text_size(l.size)
    .border_1().border_color(primary ? t.solid : t.border)
    .bg(primary ? t.solid : t.raised)
    .text_color(busy ? t.dim : primary ? t.solid_foreground : t.foreground)
    .when(!busy, (el) => el.cursor_pointer().hover((s) => s.bg(primary ? t.accent : t.hover)).on_click((_e, cx) => onClick(cx)))
    .child(busy ? "Sending…" : text);
}

export function ago(iso) {
  const minutes = Math.max(0, Math.round((Date.now() - Date.parse(iso)) / 60000));
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes}m ago`;
  if (minutes < 24 * 60) return `${Math.round(minutes / 60)}h ago`;
  return when(iso);
}

export function when(iso) {
  const at = new Date(iso);
  const time = at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return at.toDateString() === new Date().toDateString()
    ? `today ${time}`
    : `${at.toLocaleDateString([], { month: "short", day: "numeric" })} ${time}`;
}

export function clock(iso) {
  return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}
