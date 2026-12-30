// What the pages that edit config files have in common: the draft with its bar, the text boxes, and the keyboard.
import { View } from "gpui-kit";
import { v_flex, ScrollHandle } from "gpui-base";
import { nextCommand, shared, theme } from "herdr";
import { configPlaces, configRevision } from "egregore";
import { Controls, readFont } from "./controls.js";
import { Fields } from "./fields.js";
import { Library } from "./library.js";
import { Models } from "./models.js";
import { Prompts } from "./prompts.js";
import { SaveBar } from "./savebar.js";
import { Values } from "./values.js";

export class SettingsPage extends View {
  start(cx) {
    this.v = new Values();
    this.fields = new Fields(this);
    this.controls = new Controls(this);
    this.models = new Models(this);
    this.prompts = new Prompts(this);
    this.parts = { library: new Library(this) };
    this.savebar = new SaveBar(this);
    // The project whose settings the page shows, or null for this computer.
    this.place = null;
    this.ui = { prompt: null, server: null, serverError: null };
    this.t = theme();
    this.width = 1280;
    this.height = 800;
    this.handle = cx.focus_handle();
    this.menuFocus = cx.focus_handle();
    this.menuScroll = ScrollHandle.new();
    this.scroll = ScrollHandle.new();
    this.models.load(cx);
    cx.spawn(async cx => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") this.handle.focus();
        cx.notify();
      }
    });
    this.fields.listen(cx, cx => {
      this.fields.finish(cx);
      if (this.isStale) this.savebar.preview(cx);
      this.isStale = false;
    });
  }

  shortName(project) {
    return this.v.shortName(project);
  }

  // Runs what a press does, after what is typed in a box is taken.
  press(change, cx) {
    this.fields.settleAll(cx);
    this.act(change, cx);
  }

  // Runs what can change the draft, and asks what the draft then does.
  act(change, cx) {
    const { version } = this.v;
    change(cx);
    if (this.v.version !== version) this.changed(cx);
    cx.notify();
  }

  changed(cx) {
    this.savebar.dismiss();
    this.savebar.preview(cx);
    cx.notify();
  }

  // Takes the files as they are now, when they are not as they were.
  readPlaces() {
    const revision = configRevision();
    if (revision === this.placesRead) return;
    this.placesRead = revision;
    this.v.load(configPlaces());
    this.isStale = this.v.draft.size > 0;
  }

  // Runs after each preview. The Config page shows a project that was added.
  openAdded(_cx) {}

  // Reads what a draw shows. Each `render` calls it first.
  beginDraw() {
    this.t = theme();
    readFont();
    this.readPlaces();
    this.fields.begin();
  }

  // What another part of the window asked the page to open, once for each time it asks, or null.
  takeOpen(key) {
    const open = shared(key);
    if (!open || !this.v.live.length || String(open.at) === localStorage.getItem("opened")) return null;
    localStorage.setItem("opened", String(open.at));
    return open;
  }

  // The element that holds the whole page.
  frame(id) {
    const { t } = this;
    // The boxes that this draw asks for are made after it.
    this.fields.wake?.();
    return v_flex().id(id).size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4).track_focus(this.handle)
      .on_key_down((e, cx) => { if (e.key === "tab" && !this.byKeyboard) { this.byKeyboard = true; cx.notify(); } })
      .on_mouse_down("left", (_e, cx) => { if (this.byKeyboard) { this.byKeyboard = false; cx.notify(); } })
      .on_size_change(({ width, height }, cx) => {
        this.width = width;
        this.height = height;
        cx.notify();
      });
  }
}
