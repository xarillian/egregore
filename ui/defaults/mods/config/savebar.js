// The bar at the bottom: what a save writes, Save, and what comes after it.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { previewConfig, saveConfig } from "egregore";
import { exec } from "herdr";
import { mono } from "./controls.js";

// Hooks of the project run in a commit, and may check the whole project.
const COMMIT_TIMEOUT = 600000;
const plural = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;

// Lines of one kind that follow each other, as one block, so that a long change is few elements to draw.
export function blocks(lines) {
  const found = [];
  for (const { kind, text } of lines) {
    if (found.at(-1)?.kind === kind) found.at(-1).texts.push(text);
    else found.push({ kind, texts: [text] });
  }
  return found;
}

export class SaveBar {
  constructor(page) {
    this.page = page;
    this.isOpen = false;
    this.error = null;
    // What the last save wrote, until the next change.
    this.saved = null;
    this.isWriting = false;
  }

  // Asks what the draft would do. One question is out at a time, and the draft at its answer is the next one, so typing
  // does not start a check for each key press.
  preview(cx) {
    this.isStale = true;
    if (this.isAsking) return;
    this.isAsking = true;
    cx.spawn(async cx => {
      while (this.isStale) {
        this.isStale = false;
        await this.ask();
        cx.notify();
      }
      this.isAsking = false;
    });
  }

  async ask() {
    const { v } = this.page;
    const { version } = v;
    this.previewError = null;
    if (!v.draft.size) return;
    try {
      v.show(await previewConfig(v.changes()), version);
    } catch (error) {
      if (version === v.version) this.previewError = error.message;
    }
  }

  // Forgets what an earlier save or refusal said.
  dismiss() {
    if (this.isWriting) return;
    this.saved = null;
    this.error = null;
  }

  // Writes `changes`, and shows the files as they are after it.
  write(changes, seen, done, cx) {
    const { v } = this.page;
    this.isWriting = true;
    this.error = null;
    cx.spawn(async cx => {
      try {
        const { places, files } = await saveConfig(changes, seen);
        v.load({ places, error: null });
        done(files);
        v.touch();
      } catch (error) {
        this.error = error.message;
      }
      this.isWriting = false;
      this.preview(cx);
      cx.notify();
    });
  }

  save(cx) {
    const { v } = this.page;
    // The press can take what was typed last, which nothing has checked yet.
    if (!v.isPreviewed()) return;
    const [draft, count] = [new Map(v.draft), v.count()];
    this.write(v.changes(), v.seen(), files => {
      v.settle(draft);
      this.isOpen = false;
      this.saved = { files, draft, count, projects: this.projects(files) };
    }, cx);
  }

  // Puts back what the last save wrote over, and its changes as a draft.
  undo(cx) {
    const { v } = this.page;
    const { files, draft } = this.saved;
    const changes = files.map(({ path, before }) => ({ path, text: before }));
    this.write(changes, Object.fromEntries(files.map(({ path, after }) => [path, after])), () => {
      this.saved = null;
      v.draft = new Map([...draft, ...v.draft]);
    }, cx);
  }

  // The projects whose files a save changed, each of which can commit them.
  projects(files) {
    const { v } = this.page;
    return v.known().filter(place => place.root).map(place => ({ project: place.project, root: place.root, state: "ready",
      files: files.filter(({ path }) => v.ownerOf(path) === place) })).filter(({ files }) => files.length);
  }

  // Commits the saved files alone, and leaves what else is staged as it is.
  commit(project, cx) {
    const git = async (...args) => {
      const { code, stdout, stderr } = await exec("git", args, { cwd: project.root, timeout: COMMIT_TIMEOUT });
      if (code !== 0) throw Error((stderr || stdout).trim() || `git ended with exit code ${code}`);
      return stdout;
    };
    const names = project.files.map(({ path }) => path.slice(project.root.length + 1));
    project.state = "committing";
    this.error = null;
    cx.spawn(async cx => {
      try {
        // Git refuses a commit that names an ignored file, or a deleted one that it never held.
        const status = await git("status", "--porcelain", "-z", "--no-renames", "--untracked-files=all", "--", ...names);
        const changed = status.split("\0").filter(Boolean).map(line => line.slice(3));
        const left = project.files.filter(({ after }, i) => after !== null && !changed.includes(names[i])).map(({ path }) => path);
        if (changed.length) {
          await git("add", "--", ...changed);
          await git("commit", "--only", "-m", "chore: change egregore settings", "--", ...changed);
        }
        project.state = "committed";
        if (left.length) this.error = `The commit leaves out ${left.join(", ")}, because git ignores it or already has this text.`;
      } catch (error) {
        project.state = "ready";
        this.error = error.message;
      }
      cx.notify();
    });
  }

  lines(files) {
    const { t } = this.page;
    const line = { table: ["  ", el => el.opacity(0.65)], added: ["+ ", el => el.font_semibold()], removed: ["- ", el => el.opacity(0.65).line_through()] };
    return mono(v_flex().id("config-lines").w_full().max_h(Math.max(120, Math.round(this.page.height * 0.4))).overflow_y_scroll().text_size(13).line_height(1.6).pb(10).border_b_1().border_color(t.muted))
      .children(files.map(file => v_flex().w_full().mt(8).child(div().text_size(13).font_semibold().child(file.path))
        .children(blocks(file.lines).map(({ kind, texts }) => line[kind][1](div().w_full()).child(texts.map(text => `${line[kind][0]}${text}`).join("\n"))))));
  }

  // Why the draft cannot be saved, for reasons that no row on the page shows.
  reason() {
    const { v } = this.page;
    return this.error ?? this.previewError ?? v.refusals()[0]?.reason ?? null;
  }

  button(id, label, act, { isMain = false, isOff = false } = {}) {
    const { t, controls } = this.page;
    return controls.press(id, act, { isOff, label }).px(12).py(5).when(isMain, el => el.bg(t.yellow).text_color("#1a1a18").font_semibold())
      .when(isOff, el => el.opacity(0.5)).when(!isOff && !isMain, el => el.hover(s => s.bg(t.muted))).child(label);
  }

  // Whether something waits to be saved, undone, or read.
  get isShown() {
    return this.page.v.draft.size > 0 || this.saved !== null || Boolean(this.reason());
  }

  draw() {
    const { t, v } = this.page;
    const reason = this.reason();
    if (!this.isShown) return div();
    const bar = h_flex().w_full().flex_wrap().items_center().gap(6).children(v.draft.size ? this.draft() : this.done());
    return v_flex().id("savebar").flex_none().w_full().px(16).py(9).gap(8).bg(t.solid).text_color(t.solid_foreground)
      .when(this.isOpen && v.draft.size > 0 && v.preview !== null, el => el.child(this.lines(v.preview?.files ?? [])))
      .when(reason !== null, el => el.child(div().id("save-error").w_full().px(12).border_l_6().border_color(t.red).child(reason ?? "")))
      .child(bar);
  }

  draft() {
    const { v } = this.page;
    const isRefused = !v.isPreviewed() || v.refusals().length > 0 || Boolean(this.previewError);
    return [
      this.button("config-changes", plural(v.count(), "change"), () => { this.isOpen = !this.isOpen; }), div().flex_1(),
      this.button("config-discard", "Discard", () => { v.discard(); this.isOpen = false; this.dismiss(); }),
      this.button("config-save", this.isWriting ? "Saving" : "Save", cx => this.save(cx), { isMain: true, isOff: isRefused || this.isWriting }),
    ];
  }

  done() {
    if (!this.saved) return [div().flex_1(), this.button("config-close", "Close", () => this.dismiss())];
    const { count, projects } = this.saved;
    const names = { ready: "Commit", committing: "Committing", committed: "Committed" };
    const label = ({ state, project }) => projects.length > 1 ? `${names[state]} in ${this.page.shortName(project)}` : names[state];
    return [
      div().px(12).child(`Saved ${plural(count, "change")}`), div().flex_1(),
      this.button("config-undo", "Undo", cx => this.undo(cx), { isOff: this.isWriting || projects.some(({ state }) => state !== "ready") }),
      ...projects.map(project => this.button(`config-commit-${project.project}`, label(project), cx => this.commit(project, cx), { isMain: project.state === "ready", isOff: project.state !== "ready" })),
    ];
  }
}
