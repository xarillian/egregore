// One of Egregore's decision panes, picked by the `view` prop egregore gives it when it opens the pane beside the
// demiurge: "decisions" (pending, and the answered history), "approvals", or "spec-reviews". Every refresh asks the
// egregore CLI, so the pane shows what the ledger holds; a write to the ledger's folder or a 30 s tick refreshes it.

import { View, div } from "gpui-kit";
import { v_flex, h_flex, TextareaState, InputState, Input } from "gpui-base";
import { panes, props, run, watchFolder, window, checking } from "herdr";
import { answer, answeredDecisions, judge, pendingDecisions, pendingSpecs, useProgram } from "./ledger.js";
import { approvalCard, decisionCard, history, historyEntry, specCard } from "./cards.js";
import { caption, link, look } from "./look.js";

const VIEWS = {
  decisions: { empty: "None pending.", load: async () => pick(await pendingDecisions(), "decision") },
  approvals: { empty: null, load: async () => pick(await pendingDecisions(), "approval") },
  "spec-reviews": { empty: null, load: async () => { const out = await pendingSpecs(); return { ledger: out.ledger, items: out.specs }; } },
};
const HISTORY = { load: async (find) => { const out = await answeredDecisions(find); return { ledger: out.ledger, items: out.decisions }; } };
const SETTLE_MS = 2000;

function pick(listing, kind) {
  return { ledger: listing.ledger, items: listing.decisions.filter((d) => d.kind === kind) };
}

export default class DecisionPane extends View {
  init(_props, cx) {
    this.view = VIEWS[props()?.view] ? props().view : "decisions";
    useProgram(props()?.egregore);
    this.showing = "pending";
    this.items = [];
    this.drafts = new Map();
    this.busy = new Set();
    this.refit = true;
    this.search = InputState.new({ placeholder: "id or text" });
    this.search.on("change", (_e, cx) => this.refresh(cx));
    if (checking()) return;
    this.refresh(cx);
    cx.timer.every(30000, (cx) => { if (window()?.visible) this.refresh(cx); });
    cx.timer.every(1000, (cx) => { if (this.view === "spec-reviews" && this.items.length && window()?.visible) cx.notify(); });
  }

  async close() {
    this.watching = null;
    this.pendingWatch?.cancel();
    for (const draft of this.drafts.values()) draft.release();
  }

  refresh(cx) {
    if (this.loading) { this.stale = true; return; }
    this.loading = true;
    cx.spawn(async (cx) => {
      try {
        const { ledger, items } = this.showing === "history" ? await HISTORY.load(this.search.value().trim()) : await VIEWS[this.view].load();
        if (items.length !== this.items.length) this.refit = true;
        this.items = items;
        this.keepDrafts();
        this.error = null;
        this.watch(dirOf(ledger), cx);
      } catch (err) {
        this.error = String(err?.message ?? err);
      }
      this.loading = false;
      this.loaded = true;
      cx.notify();
      if (this.stale) { this.stale = false; this.refresh(cx); }
    });
  }

  keepDrafts() {
    if (this.showing === "history") return;
    const live = new Set(this.items.map((item) => item.id));
    for (const [id, draft] of this.drafts) if (!live.has(id)) { draft.release(); this.drafts.delete(id); }
    for (const item of this.items) {
      if (item.id === undefined || this.drafts.has(item.id)) continue;
      this.drafts.set(item.id, item.kind === "approval"
        ? InputState.new({ placeholder: "Note" })
        : TextareaState.new({ placeholder: "Answer", rows: 3 }));
    }
  }

  // Watches the ledger's folder and refreshes once writes settle, so an answer from the terminal or the demiurge
  // shows here without waiting for the next tick.
  watch(dir, cx) {
    if (!dir || this.watching === dir) return;
    this.watching = dir;
    cx.spawn(async (cx) => {
      while (this.watching === dir) {
        this.pendingWatch = watchFolder(dir);
        const paths = await this.pendingWatch;
        if (!paths.length) return;
        if (this.settling) continue;
        this.settling = true;
        cx.timer.after(SETTLE_MS, (cx) => { this.settling = false; this.refresh(cx); });
      }
    });
  }

  submit(item, cx, verdict) {
    const text = this.drafts.get(item.id)?.value().trim() ?? "";
    if (verdict === undefined && !text) return;
    this.busy.add(item.id);
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        await (verdict === undefined ? answer(item.id, text) : judge(item.id, verdict, text));
      } catch (err) {
        this.error = String(err?.message ?? err);
      }
      this.busy.delete(item.id);
      this.refresh(cx);
    });
  }

  actions(item) {
    return {
      draft: this.drafts.get(item.id),
      busy: this.busy.has(item.id),
      submit: (cx, verdict) => this.submit(item, cx, verdict),
      open: (url, cx) => cx.open_url(url),
      focus: (terminal) => run("agent.focus", { terminal }),
    };
  }

  show(which, cx) {
    if (this.showing === which) return;
    this.showing = which;
    this.items = [];
    this.loaded = false;
    this.refresh(cx);
  }

  render(cx) {
    const l = look();
    const content = v_flex().id("egregore-pane-content").p(12).gap(12)
      .on_size_change((size, cx) => { this.contentHeight = size.height; this.fit(cx); })
      .when(Boolean(this.error), (el) => el.child(this.failure(l, cx)))
      .when(this.showing === "history", (el) => el.child(Input.new(this.search)))
      .children(this.body(l));
    return v_flex().id("egregore-pane").size_full().min_h(0).bg(l.t.background).text_color(l.t.foreground).text_size(l.size)
      .when(Boolean(l.font), (el) => el.font_family(l.font))
      .on_size_change((size, cx) => { this.paneHeight = size.height; this.fit(cx); })
      .when(this.view === "decisions", (el) => el.child(this.tabs(l)))
      .child(v_flex().id("egregore-pane-body").flex_1().min_h(0).overflow_y_scrollbar().mode("always").child(content));
  }

  // Sizes the spec review pane to its cards whenever their number changes, down to Herdr's title strip when none
  // waits, so an idle pane takes no room from the two above it. Space it gives up goes to the pane above.
  fit(cx) {
    if (this.view !== "spec-reviews" || !this.refit || this.paneHeight === undefined || this.contentHeight === undefined) return;
    const pane = props()?.pane ?? panes().find((p) => p.mod === "egregore" && p.name === "Spec reviews")?.pane;
    if (!pane) return;
    this.refit = false;
    const spare = this.items.length ? this.paneHeight - this.contentHeight : this.paneHeight;
    if (Math.abs(spare) < 4) return;
    run("pane.resize", { pane, direction: spare > 0 ? "down" : "up", px: Math.ceil(Math.abs(spare)) });
  }

  tabs(l) {
    return h_flex().h(30).flex_none().px(12).gap(14).items_center().border_b_1().border_color(l.t.input ?? l.t.border)
      .text_size(l.size - 1).text_color(l.t.muted)
      .child(this.tab("pending", "Pending", l))
      .child(this.tab("history", "History", l));
  }

  tab(which, label, l) {
    const on = this.showing === which;
    return div().id(`tab-${which}`).cursor_pointer().text_color(on ? l.t.foreground : l.t.muted)
      .when(on, (el) => el.border_b_1().border_color(l.t.foreground))
      .on_click((_e, cx) => { this.show(which, cx); cx.notify(); })
      .child(label);
  }

  body(l) {
    if (!this.loaded) return this.view === "spec-reviews" ? [] : [caption("Loading…", l)];
    if (this.showing === "history") {
      if (!this.items.length) return [caption(this.search.value().trim() ? "No match." : "None answered.", l)];
      return [history(this.items.map((d, i) => historyEntry(d, i === 0, l, this.actions(d))))];
    }
    if (!this.items.length) return VIEWS[this.view].empty ? [caption(VIEWS[this.view].empty, l)] : [];
    if (this.view === "spec-reviews") return this.items.map((s) => specCard(s, l, this.actions(s)));
    if (this.view === "approvals") return this.items.map((d) => approvalCard(d, l, this.actions(d)));
    const count = this.items.length;
    return this.items.map((d, i) => decisionCard(d, { index: i + 1, count, behind: i === 0 ? count - 1 : 0 }, l, this.actions(d)));
  }

  failure(l, cx) {
    return v_flex().gap(6).p(10).rounded(6).border_1().border_color(l.t.blocked)
      .child(div().text_color(l.t.blocked).child(this.error))
      .child(link("retry", "Retry", l, (cx) => this.refresh(cx)));
  }
}

function dirOf(path) {
  return typeof path === "string" && path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : null;
}
