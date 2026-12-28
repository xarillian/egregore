// How notifications look. Anything can post one with notify({ title, body,
// level, icon, action }); replace this mod to restyle them all. Click to
// run its action (e.g. go to the agent) and dismiss it.

import { View, div, image } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { props, closeOverlay, run, theme } from "herdr";

// The level's mark: red for what needs the operator, else the notification's own text color.
function levelMark(t, level) {
  const mark = div().size(8).flex_none();
  if (level === "error") return mark.bg(t.red);
  if (level === "warning") return mark.border_2().border_color(t.red);
  if (level === "success") return mark.rounded_full().bg(t.solid_foreground);
  return mark.rounded_full().border_2().border_color(t.solid_foreground);
}

export default class Toast extends View {
  render(cx) {
    const t = theme();
    const quiet = t.solid_foreground.slice(0, 7) + "bf";
    const p = props() ?? {};
    const login = /^([a-z0-9][a-z0-9_.-]{0,31}) needs login; run hc machine login \1$/.exec(p.body ?? "");
    const command = login ? `hc machine login ${login[1]}` : null;
    const text = (value) => p.fitHeight
      ? div().child(value)
      : div().truncate().child(typeof value === "string" ? value.split("\n", 1)[0] : value);
    return h_flex()
      .id("toast")
      .when(p.fitHeight, (el) => el.w_full().min_h(70).flex_none().py(12))
      .when(!p.fitHeight, (el) => el.size_full())
      .px(18)
      .gap(12)
      .items_center()
      .bg(t.solid)
      .cursor_pointer()
      .hover((s) => s.opacity(0.92))
      .on_click(() => {
        if (p.action?.name) run(p.action.name, p.action.args ?? {});
        closeOverlay(p.overlay);
      })
      .child(p.icon ? image(p.icon).w(18).h(18).flex_none() : levelMark(t, p.level))
      .child(
        v_flex()
          .flex_1()
          .overflow_hidden()
          .child(text(login ? `${login[1]} needs a login: run` : p.title ?? "").font_semibold().text_size(15).text_color(t.solid_foreground))
          .when(!login && Boolean(p.body), (el) => el.child(text(p.body).text_size(14).text_color(quiet)))
          .when(Boolean(login), (el) => el.child(h_flex().gap(8).items_center()
            .child(div().flex_1().min_w(0).truncate().tooltip(command).text_size(14).text_color(quiet).child(command))
            .child(div().id("toast-login-copy").flex_none().px(6).py(3).bg(t.background)
              .text_size(14).text_color(t.foreground).cursor_pointer().hover(s => s.bg(t.hover))
              .on_click((_e, cx) => { cx.stop_propagation(); cx.write_to_clipboard(command); this.copied = true; cx.notify(); })
              .child(this.copied ? "Copied" : "Copy")))),
      );
  }
}
