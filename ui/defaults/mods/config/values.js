// What the config files hold, with the changes that wait for Save on top. Draws nothing, so tests can run it alone.

export const same = (a, b) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null);

// The dotted key of `steps`, as `configPlaces()` spells it.
export function dotted(steps) {
  return steps.map((step, i) => {
    if (typeof step === "number") return `[${step}]`;
    const name = /^[A-Za-z0-9_-]+$/.test(step) ? step : JSON.stringify(step);
    return i ? `.${name}` : name;
  }).join("");
}

// The steps of a dotted key, whose parts may be quoted.
export function steps(key) {
  const parts = key.match(/"(?:[^"\\]|\\.)*"|\[\d+\]|[^.[\]"]+/g) ?? [];
  return parts.map(part => part[0] === '"' ? JSON.parse(part) : part[0] === "[" ? Number(part.slice(1, -1)) : part);
}

// The tables of a manifest that `[defaults]` in the machine config also takes.
export const DEFAULTED = new Set(["ci", "classifier", "forge", "graph", "lint", "review", "snags", "spec", "triage", "worktree"]);

const RULE_KEYS = { issues: "starts_on", review: "merges_on", lints: "merges_on" };
export const RULE_FOLDERS = { issues: ".agents/classifiers/issues", review: ".agents/classifiers/review", lints: ".agents/lints" };

const idOf = change => "text" in change ? change.path : `${change.path}\n${JSON.stringify(change.key)}`;
const isText = change => "text" in change;
// Whether a change writes the table at `key` of the file at `path`, or something in it.
export const isUnder = (change, { path, key }) => change.path === path && change.key !== undefined && same(change.key.slice(0, key.length), key);
export const isDocument = path => /\/(AGENTS|CLAUDE)\.md$/.test(path);

export class Values {
  constructor() {
    // The places as the files are on disk.
    this.live = [];
    this.error = null;
    this.draft = new Map();
    // What each drafted text replaces: the text of its file when the person began to change it.
    this.bases = new Map();
    // The projects that a change adds, as the first preview after it reads them.
    this.added = [];
    // The name of a project just added, until the page can show it.
    this.adding = null;
    // What the last preview says of the draft at its `version`. Its `ids` are those of the changes.
    this.preview = null;
    this.version = 0;
  }

  // Takes what `configPlaces()` returns. A change that a file now holds is no longer one.
  load({ places, error }) {
    this.live = places;
    this.error = error;
    this.added = this.added.filter(place => !this.live.some(({ project }) => project === place.project));
    for (const [id, change] of this.draft) if (same(this.onDisk(change), changed(change))) this.drop(id);
  }

  places() {
    return this.preview?.places ?? this.live;
  }

  // The place of a project, or of this computer for null.
  place(project) {
    return this.places().find(place => place.project === project) ?? null;
  }

  livePlace(project) {
    return this.known().find(place => place.project === project) ?? null;
  }

  // The project whose checkout holds a file: the nearest one, when one checkout is in another.
  ownerOf(path) {
    const holders = this.known().filter(({ root }) => root !== null && path.startsWith(`${root}/`));
    return holders.sort((a, b) => b.root.length - a.root.length)[0] ?? null;
  }

  known() {
    return [...this.live, ...this.added];
  }

  // Changes -------------------------------------------------------------------

  // The value that a change would replace: null for one the file does not set.
  onDisk(change) {
    const place = this.known().find(place => place.path === change.path);
    if (isText(change)) return this.textOnDisk(change.path);
    if (!place) return this.ruleValue(this.known().flatMap(place => place.rules).find(rule => rule.path === change.path), change.key);
    if (typeof change.key.at(-1) === "number") return this.entry(place, change.key);
    const setting = place.settings[dotted(change.key)];
    if (!setting) return tableOnDisk(place, change.key);
    if (setting.source !== "file") return null;
    return "toml" in change ? tomlText(setting.value) : setting.value;
  }

  textOnDisk(path) {
    for (const place of this.known()) {
      // A rule is read as fields, and only a delete of its file asks for its text.
      if (place.rules.some(rule => rule.path === path)) return "";
      const file = [...place.documents, ...place.lists].find(file => file.path === path);
      if (file) return file.text;
      const template = place.templates.find(template => template.path === path);
      if (template) return template.source === "file" ? template.text : null;
    }
    return null;
  }

  // An entry of a list of tables, or null where there is none.
  entry(place, key) {
    const prefix = `${dotted(key)}.`;
    const fields = Object.entries(place.settings).filter(([name]) => name.startsWith(prefix));
    return fields.length ? Object.fromEntries(fields.map(([name, { value }]) => [name.slice(prefix.length), value])) : null;
  }

  ruleValue(file, [name, answer]) {
    if (!file?.rule) return null;
    const { question, answers, options } = file.rule;
    if (name === "instructions") return question;
    if (name === "criteria") return answers.find(a => a.name === answer)?.text ?? null;
    if (name === RULE_KEYS[file.kind]) return answers.filter(a => a.passes).map(a => a.name);
    return options[name] ?? null;
  }

  // Drafts a change, or drops it when the file already says so.
  put(change) {
    const id = idOf(change);
    if (same(changed(change), this.onDisk(change)) && !this.isNewRule(change.path)) this.draft.delete(id);
    else {
      if (isText(change) && !this.draft.has(id)) this.bases.set(id, this.onDisk(change));
      this.draft.set(id, change);
    }
    this.touch();
  }

  drop(id) {
    this.draft.delete(id);
    this.touch();
  }

  touch() {
    this.version++;
    if (this.draft.size) return;
    this.preview = null;
    this.added = [];
    this.adding = null;
  }

  discard() {
    this.draft.clear();
    this.touch();
  }

  // Takes the changes of a save out of the draft. What the person changed while it ran stays.
  settle(sent) {
    for (const [id, change] of sent) {
      if (this.draft.get(id) === change) this.draft.delete(id);
      else if (isText(change) && this.draft.has(id)) this.bases.set(id, change.text);
    }
    this.touch();
  }

  changes() {
    return [...this.draft.values()];
  }

  // How many changes the person made. A new rule is one, although it is written key by key.
  count() {
    return new Set([...this.draft].map(([id, change]) => this.isNewRule(change.path) ? change.path : id)).size;
  }

  // Keeps what `previewConfig` answered, unless the draft has changed since it was asked.
  show(preview, version) {
    if (version !== this.version || !this.draft.size) return false;
    this.preview = { ...preview, version, ids: [...this.draft.keys()] };
    this.added.push(...preview.places.filter(place => !this.known().some(({ project }) => project === place.project)));
    return true;
  }

  isPreviewed() {
    return this.draft.size === 0 || this.preview?.version === this.version;
  }

  refusals() {
    // A drafted text replaces its whole file, so it would undo what someone else wrote there meanwhile.
    const overtaken = [...this.draft].filter(([id, change]) => isText(change) && this.bases.get(id) !== this.onDisk(change))
      .map(([id, { path }]) => ({ id, path, reason: `${path} changed since you began to edit it. Copy what you need, and discard your changes to see the new text.` }));
    return [...overtaken, ...(this.preview?.refusals ?? []).map(refusal => ({ ...refusal, id: this.preview.ids[refusal.change] ?? null }))];
  }

  refusal(path, key) {
    const id = idOf(key ? { path, key } : { path, text: null });
    return this.refusals().find(refusal => refusal.id === id)?.reason ?? null;
  }

  // The text of each file as the person saw it, for `saveConfig`.
  seen() {
    return Object.fromEntries((this.preview?.files ?? []).map(file => [file.path, file.before]));
  }

  // Settings ------------------------------------------------------------------

  // Where a setting is written on a place: its file, and its key there.
  target(project, key) {
    const place = this.place(project);
    const isDefault = project === null && DEFAULTED.has(key[0]);
    return { project, path: place?.path ?? "", key: isDefault ? ["defaults", ...key] : key };
  }

  // A setting as it is shown: its value, whether this place's own file sets it, whether it comes from Global, and
  // whether it is changed. `inCi` reads it as review triage in CI does, without this computer.
  read(project, key, inCi = false) {
    const target = this.target(project, key);
    const place = this.place(project);
    const change = this.draft.get(idOf(target));
    const setting = place?.settings[dotted(target.key)];
    const shown = { ...target, isChanged: change !== undefined };
    if (change && changed(change) !== null) return { ...shown, value: changed(change), own: true, fromGlobal: false };
    const isOwn = setting?.source === "file" && !change;
    const fromGlobal = setting?.source === "defaults" && !(inCi && place.ci);
    // Each role gets the table of this computer's config under the project's own. Lists of the two join, so rows show both.
    const global = project !== null && !isOwn && key[0] === "agents" ? this.read(null, key) : null;
    if (global?.own && !Array.isArray(global.value)) return { ...shown, value: global.value, own: false, fromGlobal: true };
    const value = setting?.source === "defaults" && inCi && place.ci ? place.ci[dotted(target.key)] : setting?.value;
    return { ...shown, value: value ?? null, own: isOwn, fromGlobal };
  }

  value(project, key, inCi) {
    return this.read(project, key, inCi).value;
  }

  // Whether a project's file is TOML that egregore can read. `forge.kind` has a value in every file that is.
  isRead(project) {
    return (this.place(project)?.settings["forge.kind"]?.value ?? null) !== null;
  }

  // Whether the place or Global sets a key, now or in the draft. egregore's own default does not count.
  isSet(project, key) {
    const { own, fromGlobal } = this.read(project, key);
    return own || fromGlobal;
  }

  // Whether the place's own file or the draft sets any key of a table.
  hasOwn(project, table) {
    return this.names(project, table).some(name => this.read(project, [...table, name]).own);
  }

  set(project, key, value) {
    const { path, key: at } = this.target(project, key);
    this.put({ path, key: at, value });
  }

  setToml(project, key, toml) {
    const { path, key: at } = this.target(project, key);
    this.put({ path, key: at, toml });
  }

  isChanged(project, key) {
    return this.draft.has(idOf(this.target(project, key)));
  }

  // The names that a table's keys give, such as the harnesses under `harnesses`.
  names(project, table) {
    const depth = table.length;
    const inPlace = Object.entries(this.place(project)?.settings ?? {})
      .filter(([key, { value }]) => key.startsWith(`${dotted(table)}.`) && value !== null).map(([key]) => steps(key)[depth]);
    const target = this.target(project, table);
    const drafted = this.changes().filter(change => isUnder(change, target) && change.key.length > target.key.length && changed(change) !== null)
      .map(change => change.key[target.key.length]);
    return [...new Set([...inPlace, ...drafted])];
  }

  // Removes a table with the changes to its keys.
  removeTable(project, key) {
    const target = this.target(project, key);
    for (const [id, change] of this.draft) if (isUnder(change, target)) this.drop(id);
    this.put({ path: target.path, key: target.key, value: null });
  }

  // Role slots ----------------------------------------------------------------

  // The entries of `[[role_slots]]`: those of the file with their changes, without the removed ones, then the new ones.
  slots() {
    const place = this.livePlace(null);
    if (!place) return [];
    const found = [];
    for (let index = 0; ; index++) {
      const written = this.entry(place, ["role_slots", index]);
      const change = this.draft.get(idOf({ path: place.path, key: ["role_slots", index] }));
      if (!written && !change) return found;
      if (change && change.value === null) continue;
      found.push({ index, isNew: !written, fields: { ...written, ...change?.value } });
      for (const [, edit] of this.draft)
        if (edit.path === place.path && edit.key?.length === 3 && edit.key[0] === "role_slots" && edit.key[1] === index)
          found.at(-1).fields[edit.key[2]] = edit.value;
    }
  }

  setSlot(slot, field, value) {
    const { path } = this.livePlace(null);
    if (!slot.isNew) return this.put({ path, key: ["role_slots", slot.index, field], value });
    const fields = Object.fromEntries(Object.entries({ ...slot.fields, [field]: value }).filter(([, v]) => v !== null));
    this.put({ path, key: ["role_slots", slot.index], value: fields });
  }

  addSlot(fields) {
    const place = this.livePlace(null);
    let index = 0;
    while (this.entry(place, ["role_slots", index]) || this.draft.has(idOf({ path: place.path, key: ["role_slots", index] }))) index++;
    this.put({ path: place.path, key: ["role_slots", index], value: fields });
  }

  removeSlot(slot) {
    const { path } = this.livePlace(null);
    const isEntry = change => change.path === path && change.key?.[0] === "role_slots";
    for (const [id, change] of this.draft) if (isEntry(change) && change.key[1] === slot.index) this.draft.delete(id);
    if (!slot.isNew) return this.put({ path, key: ["role_slots", slot.index], value: null });
    // The new entries after it move up, so that each still follows the last one.
    const later = this.changes().filter(change => isEntry(change) && change.key.length === 2 && change.key[1] > slot.index && change.value);
    for (const change of later) this.draft.delete(idOf(change));
    for (const change of later) this.draft.set(idOf({ path, key: ["role_slots", change.key[1] - 1] }), { ...change, key: ["role_slots", change.key[1] - 1] });
    this.touch();
  }

  // Rules ---------------------------------------------------------------------

  isNewRule(path) {
    return /\/\.agents\/(classifiers\/\w+|lints)\/[^/]+\.yml$/.test(path) && !this.known().some(place => place.rules.some(rule => rule.path === path));
  }

  // The rule files of a project as the changes leave them.
  rules(project, kind) {
    const place = this.livePlace(project);
    if (!place) return [];
    const written = place.rules.filter(rule => rule.kind === kind && !this.isDeleted(rule.path));
    const folder = `${place.root}/${RULE_FOLDERS[kind]}/`;
    const added = [...new Set(this.changes().filter(change => change.path.startsWith(folder) && this.isNewRule(change.path)).map(change => change.path))]
      .map(path => ({ path, kind, name: path.slice(folder.length, -4), error: null, rule: { question: "", answers: [], options: {} }, isNew: true }));
    return [...written, ...added].map(file => this.withChanges(file));
  }

  isDeleted(path) {
    const change = this.draft.get(path);
    return change !== undefined && change.text === null;
  }

  withChanges(file) {
    const edits = this.changes().filter(change => change.path === file.path && change.key);
    const isChanged = file.isNew || edits.length > 0;
    if (!edits.length || !file.rule) return { ...file, isChanged };
    const rule = { question: file.rule.question, answers: file.rule.answers.map(answer => ({ ...answer })), options: { ...file.rule.options } };
    for (const { key: [name, answer], value } of edits) {
      if (name === "instructions") rule.question = value;
      else if (name === "criteria") {
        const known = rule.answers.find(a => a.name === answer);
        if (known) known.text = value;
        else rule.answers.push({ name: answer, text: value, passes: false });
      } else if (name !== RULE_KEYS[file.kind]) rule.options[name] = value;
    }
    const passing = edits.find(({ key }) => key[0] === RULE_KEYS[file.kind]);
    if (passing) for (const answer of rule.answers) answer.passes = passing.value.includes(answer.name);
    return { ...file, rule, isChanged };
  }

  setRule(file, key, value) {
    this.put({ path: file.path, key, value });
  }

  setPasses(file, name, passes) {
    const passing = file.rule.answers.filter(answer => answer.name === name ? passes : answer.passes).map(answer => answer.name);
    this.setRule(file, [RULE_KEYS[file.kind]], passing);
  }

  // Adds an empty rule, and returns its path.
  addRule(project, kind) {
    const folder = `${this.livePlace(project).root}/${RULE_FOLDERS[kind]}`;
    const taken = new Set([...this.livePlace(project).rules, ...this.rules(project, kind)].map(rule => rule.path));
    let n = 1;
    while (taken.has(`${folder}/new_rule_${n}.yml`)) n++;
    const path = `${folder}/new_rule_${n}.yml`;
    this.put({ path, key: ["instructions"], value: "" });
    this.put({ path, key: ["criteria", "yes"], value: "" });
    this.put({ path, key: ["criteria", "no"], value: "" });
    this.put({ path, key: [RULE_KEYS[kind]], value: ["no"] });
    return path;
  }

  deleteRule(file) {
    for (const [id, change] of this.draft) if (change.path === file.path) this.draft.delete(id);
    if (file.isNew) this.touch();
    else this.put({ path: file.path, text: null });
  }

  // Texts ---------------------------------------------------------------------

  // The instruction files of a project with their changes, then the new ones.
  documents(project) {
    const place = this.livePlace(project);
    if (!place) return [];
    const known = place.documents.map(file => ({ path: file.path, text: this.text(file.path) ?? "" }));
    const added = this.changes().filter(change => isText(change) && change.text !== null && this.ownerOf(change.path) === place
      && isDocument(change.path) && !known.some(file => file.path === change.path));
    return [...known, ...added.map(({ path, text }) => ({ path, text }))];
  }

  text(path) {
    const change = this.draft.get(path);
    return change ? change.text : this.textOnDisk(path);
  }

  setText(path, text) {
    this.put({ path, text });
  }
}

// The keys that a place's own file sets in the table at `key`, or null for a table that it does not have. An MCP server
// is known by its name alone.
function tableOnDisk(place, key) {
  if (key.at(-2) === "mcp_servers") return place.settings[dotted(key.slice(0, -1))]?.value?.includes(key.at(-1)) ? [] : null;
  const names = Object.entries(place.settings).filter(([name, { source }]) => source === "file" && name.startsWith(`${dotted(key)}.`)).map(([name]) => name);
  return names.length ? names : null;
}

// What a change writes, or null for one that removes.
export function changed(change) {
  if (isText(change)) return change.text;
  return "toml" in change ? change.toml : change.value;
}

// The entries of a list file, without its comments and blank lines.
export const listed = text => (text ?? "").split("\n").map(line => line.trim()).filter(line => line && !line.startsWith("#"));

export function withEntry(text, entry) {
  const before = text ?? "";
  return `${before}${before && !before.endsWith("\n") ? "\n" : ""}${entry}\n`;
}

export function withoutEntry(text, entry) {
  return text.split("\n").filter(line => line.trim() !== entry).join("\n");
}

// Thresholds ------------------------------------------------------------------

const rounded = value => Math.round(value * 100) / 100;

// Moves one threshold, and keeps it between its neighbours.
export function moved(levels, i, to) {
  const top = i ? levels[i - 1].at_least - 0.01 : 1;
  const low = (levels[i + 1].at_least || 0) + 0.01;
  return levels.map((level, j) => j === i ? { ...level, at_least: rounded(Math.min(top, Math.max(low, to))) } : level);
}

// Adds a threshold below the last one above 0.
export function withLevel(levels, result) {
  const low = levels.at(-2)?.at_least ?? 1;
  return [...levels.slice(0, -1), { at_least: rounded(low * 0.75), result }, levels.at(-1)];
}

// Text ------------------------------------------------------------------------

// A part of a word: in double quotes, in single quotes, or bare. A backslash takes the character after it as it is, and in
// double quotes only a quote or a backslash. A quote that is not closed holds the rest.
const PART = /"((?:\\["\\]|[^"])*)(?:"|$)|'([^']*)(?:'|$)|((?:\\.|[^\s"'\\]|\\$)+)/gsy;

// The words of a command as a person types it in a shell.
export function words(text) {
  const found = [];
  let isInWord = false;
  PART.lastIndex = 0;
  for (let at = 0; at < text.length;) {
    if (/\s/.test(text[at])) {
      isInWord = false;
      at++;
      continue;
    }
    PART.lastIndex = at;
    const [all, double, single, bare] = PART.exec(text);
    const part = double?.replace(/\\(["\\])/g, "$1") ?? single ?? bare.replace(/\\(.)/gs, "$1");
    if (isInWord) found[found.length - 1] += part;
    else found.push(part);
    isInWord = true;
    at += all.length;
  }
  return found;
}

// A command as `words` reads it back.
export const commandText = command => (command ?? []).map(word => /^[^\s"'\\]+$/.test(word) ? word : `"${word.replace(/["\\]/g, "\\$&")}"`).join(" ");

const inline = value => {
  if (Array.isArray(value)) return `[${value.map(inline).join(", ")}]`;
  if (value && typeof value === "object") return `{ ${Object.entries(value).map(([name, v]) => `${dotted([name])} = ${inline(v)}`).join(", ")} }`;
  return JSON.stringify(value);
};

// A table as the TOML text that a person edits.
export function tomlText(table) {
  if (typeof table === "string") return table;
  return Object.entries(table ?? {}).map(([name, value]) => `${dotted([name])} = ${inline(value)}`).join("\n");
}
