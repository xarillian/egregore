// What waits for an archon, a box to write to it, and when it woke.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { archons, dismissMail, messageArchon } from "egregore";
import { mark } from "./controls.js";
import { failed } from "./header.js";
import { SENDERS, ago, found, sender, wakeLines } from "./states.js";

export class Activity {
  constructor(page) {
    this.page = page;
    // The texts that egregore refused, by the full name of the archon.
    this.unsent = new Map();
  }

  mail(archon, item) {
    const { t, controls } = this.page;
    const who = sender(item.from_role);
    const lines = [item.title, item.body].filter(text => text.trim());
    const dismiss = () => { dismissMail(archon.full_name, item.id).catch(failed("Could not dismiss the message")); };
    // Whoever sent the text chose it, so it is drawn as it is and never as Markdown.
    const text = v_flex().flex_1().min_w(0).children((who === "you" ? lines.slice(-1) : lines).map(line => div().w_full().child(line)))
      .child(div().text_size(14).text_color(t.muted).child(ago(item.arrived_at)));
    return h_flex().id(`mail-${item.id}`).w_full().items_start().gap(10).py(8).border_t_1().border_color(t.border)
      .child(div().id(`mail-${item.id}-from`).tooltip(item.from ?? SENDERS[who]).mt(6).flex_none().child(mark(t, who))).child(text)
      .child(controls.iconButton(`mail-${item.id}-dismiss`, "x", "Dismiss", dismiss, { label: "Dismiss this message" }).self_center());
  }

  // Sends what the box holds, which leaves the box. A refused text comes back.
  send({ full_name, name }, text, cx) {
    this.unsent.delete(full_name);
    if (!text.trim()) return;
    cx.spawn(async cx => {
      try {
        await messageArchon(full_name, text.trim());
      } catch (error) {
        this.unsent.set(full_name, text);
        failed(`Could not send to ${name}`)(error);
        cx.notify();
      }
    });
  }

  form(archon) {
    const { t, controls, fields } = this.page;
    const id = `message-${archon.full_name}`;
    const label = `Message ${archon.name}`;
    return h_flex().w_full().mt(10).gap(4)
      .child(controls.text(id, { value: this.unsent.get(archon.full_name) ?? "", placeholder: label, adds: true, commit: (text, cx) => this.send(archon, text, cx) }, el => el.flex_1().accessibility_label(label)))
      .child(controls.press("message-send", () => {}, { label: "Send" }).px(10).h(35).flex().items_center().bg(t.raised).hover(s => s.bg(t.hover))
        .on_mouse_down("left", (_e, cx) => fields.submit(id, cx)).child("Send"));
  }

  wake(wake, i) {
    const { t } = this.page;
    const [reason, outcome] = wakeLines(wake);
    return h_flex().id(`wake-${i}`).w_full().items_start().py(7).border_t_1().border_color(t.border)
      .child(div().w(62).flex_none().text_color(t.muted).child(ago(wake.fired_at)))
      .child(v_flex().flex_1().min_w(0).child(reason).child(div().text_size(14).text_color(t.muted).child(outcome)));
  }

  draw(archon) {
    const { t } = this.page;
    const { activity } = found(archons(), archon);
    const [mail, wakes] = [activity?.mail ?? [], activity?.wakes ?? []];
    const quiet = text => div().text_color(t.muted).child(text);
    const heading = text => div().mb(6).text_size(18).font_semibold().child(text);
    return v_flex().id("archon-activity").w_full().child(heading("Mailbox"))
      .children(mail.length ? mail.map(item => this.mail(archon, item)) : [quiet("Empty")])
      .children(activity ? [this.form(archon)] : [])
      .child(heading("Wakes").mt(28)).children(wakes.length ? wakes.map((wake, i) => this.wake(wake, i)) : [quiet("None yet")]);
  }
}
