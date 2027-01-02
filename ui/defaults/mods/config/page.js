// What the pages that edit config files have in common: the draft, the library, and the keyboard.
import { View } from "gpui-kit";
import { v_flex, ScrollHandle } from "gpui-base";
import { nextCommand } from "herdr";
import { drafting } from "./drafting.js";
import { Library } from "./library.js";
import { Models } from "./models.js";
import { Prompts } from "./prompts.js";

export class SettingsPage extends drafting(View) {
  start(cx) {
    this.startDrafting(cx);
    this.models = new Models(this);
    this.prompts = new Prompts(this);
    this.parts = { library: new Library(this) };
    // The project whose settings the page shows, or null for this computer.
    this.place = null;
    this.ui = { prompt: null, server: null, serverError: null };
    this.width = 1280;
    this.height = 800;
    this.handle = cx.focus_handle();
    this.scroll = ScrollHandle.new();
    this.models.load(cx);
    cx.spawn(async cx => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") this.handle.focus();
        cx.notify();
      }
    });
  }

  // The element that holds the whole page.
  frame(id) {
    const { t } = this;
    // The boxes that this draw asks for are made after it.
    this.fields.wake?.();
    return v_flex().id(id).size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4).track_focus(this.handle)
      .on_key_down((e, cx) => { if (e.key === "tab") this.steer("keyboard", cx); })
      .on_mouse_down("left", (_e, cx) => this.steer("mouse", cx))
      .on_size_change(({ width, height }, cx) => {
        this.width = width;
        this.height = height;
        cx.notify();
      });
  }
}
