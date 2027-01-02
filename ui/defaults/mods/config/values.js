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
export const DEFAULTED = new Set(["adversarial_review", "ci", "classifier", "forge", "graph", "lint", "review", "snags", "spec", "triage", "worktree"]);

const RULE_KEYS = { issues: "starts_on", review: "merges_on", lints: "merges_on" };
export const RULE_FOLDERS = { issues: ".agents/classifiers/issues", review: ".agents/classifiers/review", lints: ".agents/lints" };

// The tables of an archon that mean something without any key in them, so that the last key takes its table with it.
const TABLES_OF_KEYS = [["schedule"], ["watch", "factory"]];
// The tables that do something even when they are empty. Each has a key with a default, which has a value once the table is
// there.
const SET_WHEN_EMPTY = { aeon: "aeon.watch_minutes", "notify.herdr": "notify.herdr.action" };
const NEW_ISSUE = "# Description\n\n";
const NEW_PROMPT = "# Goal\n\n\n\n# Ask the operator when\n\n- \n";
// The base of a change whose table someone else changed. No file holds it, so the change stays refused.
const OVERTAKEN = "\0overtaken";
const folderOf = path => path.slice(0, path.lastIndexOf("/"));
const startsWith = (key, start) => same(key.slice(0, start.length), start);

const idOf = change => "text" in change ? change.path : `${change.path}\n${JSON.stringify(change.key)}`;
const isText = change => "text" in change;
// This computer has no issue templates, because a forge reads them from a repository.
const issueTemplatesOf = place => place?.issue_templates?.files ?? [];
// Whether a change writes the table at `key` of the file at `path`, or something in it.
export const isUnder = (change, { path, key }) => change.path === path && change.key !== undefined && same(change.key.slice(0, key.length), key);
export const isDocument = path => /\/(AGENTS|CLAUDE)\.md$/.test(path);

export class Values {
  constructor() {
    // The places as the files are on disk.
    this.live = [];
    this.error = null;
    this.draft = new Map();
    // What each change replaces: the value on disk when the person began to make it.
    this.bases = new Map();
    // The projects that a change adds, as the first preview after it reads them.
    this.added = [];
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

  // The name of a project without its owner, unless another project has it too.
  shortName(project) {
    const name = project.split("/").pop();
    return this.places().filter(place => place.project?.split("/").pop() === name).length > 1 ? project : name;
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
    const place = this.known().find(place => place.path === change.path) ?? this.placedArchons().find(archon => archon.path === change.path);
    if (isText(change)) return this.textOnDisk(change.path);
    const holder = this.known().find(({ placeholders }) => placeholders.path === change.path);
    if (holder) return holder.placeholders.texts[change.key[0]] ?? null;
    if (!place) return this.ruleValue(this.known().flatMap(place => place.rules).find(rule => rule.path === change.path), change.key);
    if (typeof change.key.at(-1) === "number") return this.entry(place, change.key);
    const setting = place.settings[dotted(change.key)];
    if (place.archons?.some(({ key }) => key.length > 0 && same(key, change.key))) return [];
    if (!setting) return tableOnDisk(place, change.key);
    if (setting.source !== "file") return null;
    return "toml" in change ? tomlText(setting.value) : setting.value;
  }

  // The value on disk as `bases` keeps it: the same for a setting written as TOML and for its removal.
  replacedBy({ toml, ...change }) {
    return this.onDisk(change);
  }

  textOnDisk(path) {
    for (const place of this.known()) {
      // A rule is read as fields, and only a delete of its file asks for its text.
      if (place.rules.some(rule => rule.path === path)) return "";
      const file = [...place.documents, ...place.lists, ...issueTemplatesOf(place)].find(file => file.path === path);
      if (file) return file.text;
      const template = place.templates.find(template => template.path === path);
      if (template) return template.source === "file" ? template.text : null;
      // Only a delete asks for the text of an archon's file.
      if (place.archons.some(archon => archon.path === path)) return "";
      const written = place.archons.find(archon => archon.prompt.path === path);
      if (written) return written.prompt.text;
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
      if (!this.draft.has(id)) this.bases.set(id, this.replacedBy(change));
      this.draft.set(id, change);
    }
    this.touch();
  }

  drop(id) {
    this.draft.delete(id);
    this.touch();
  }

  // Drops the change to exactly this key, so that a table drafted for removal stays.
  keep({ path, key }) {
    this.drop(idOf({ path, key }));
  }

  touch() {
    this.version++;
    if (this.draft.size) return;
    this.preview = null;
    this.added = [];
  }

  discard() {
    this.draft.clear();
    this.touch();
  }

  // Takes the changes of a save out of the draft. What the person changed while it ran stays.
  settle(sent) {
    for (const [id, change] of sent) if (this.draft.get(id) === change) this.draft.delete(id);
    this.rebase(sent);
    this.touch();
  }

  // Drafts again what a save wrote, once its undo has put the files back. What the person changed since then stays.
  restore(sent) {
    this.draft = new Map([...sent, ...this.draft]);
    this.rebase(sent);
  }

  // Takes the files of a save as they are now as what the draft replaces, because egregore wrote them itself.
  rebase(sent) {
    const written = new Set([...sent.values()].map(change => change.path));
    for (const [id, change] of this.draft) if (written.has(change.path)) this.bases.set(id, this.replacedBy(change));
  }

  changes() {
    return [...this.draft.values()];
  }

  // How many changes the person made. A new rule is one, although it is written key by key, and so is an archon that is
  // added or removed.
  count() {
    const whole = [...this.newArchons(), ...this.removedArchons()];
    return new Set([...this.draft].map(([id, change]) => {
      if (this.isNewRule(change.path)) return change.path;
      const archon = whole.find(archon => this.owns(archon, change));
      return archon ? `archon ${archon.full_name}` : id;
    })).size;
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
    const overtaken = [...this.draft].map(([id, change]) => ({ id, path: change.path, reason: this.overtaken(id) }));
    return [...overtaken.filter(({ reason }) => reason), ...this.previewRefusals()];
  }

  refusal(path, key) {
    const id = idOf(key ? { path, key } : { path, text: null });
    return this.overtaken(id) ?? this.previewRefusals().find(refusal => refusal.id === id)?.reason ?? null;
  }

  // Why a drafted change can no longer be saved, or null. A change replaces the whole text or value, so it would undo
  // what someone else wrote there meanwhile.
  overtaken(id) {
    const change = this.draft.get(id);
    if (!change || same(this.bases.get(id), this.replacedBy(change))) return null;
    const [what, shown] = isText(change) ? [change.path, "text"] : [`${dotted(change.key)} in ${change.path}`, "value"];
    return `${what} changed since you began to edit it. Copy what you need, and discard your changes to see the new ${shown}.`;
  }

  previewRefusals() {
    return (this.preview?.refusals ?? []).map(refusal => ({ ...refusal, id: this.preview.ids[refusal.change] ?? null }));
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

  // Removes a table with the changes to its keys. The removal is refused when one of those changes was.
  removeTable(project, key) {
    const target = this.target(project, key);
    const dropped = [...this.draft].filter(([, change]) => isUnder(change, target)).map(([id]) => id);
    const isOvertaken = dropped.some(id => this.overtaken(id));
    for (const id of dropped) this.drop(id);
    this.put({ path: target.path, key: target.key, value: null });
    if (isOvertaken) this.bases.set(idOf(target), OVERTAKEN);
  }

  // The keys of a table that this place's own file sets, with the draft on top. A table drafted for removal has none.
  table(project, key) {
    const target = this.target(project, key);
    const drafted = this.changes().filter(change => isUnder(change, target));
    const isRemoved = drafted.some(change => change.key.length === target.key.length);
    const table = isRemoved ? {} : this.tableInFile(project, target.key);
    for (const change of drafted) if (change.key.length > target.key.length) table[change.key[target.key.length]] = changed(change);
    return withoutNulls(table);
  }

  tableInFile(project, key) {
    const start = dotted(key).length + 1;
    return Object.fromEntries(writtenUnder(this.livePlace(project), key).map(([name, { value }]) => [steps(name.slice(start))[0], value]));
  }

  // Drafts what turns the table in the file into `table`: one change for each key that differs, or the removal of the
  // table when `table` is empty, because egregore's parser refuses some empty tables.
  setTable(project, key, table) {
    if (!Object.keys(table).length) return this.removeTable(project, key);
    const target = this.target(project, key);
    const bases = new Map([...this.draft.keys()].map(id => [id, this.bases.get(id)]));
    const isRemovalOvertaken = this.overtaken(idOf(target)) !== null;
    for (const [id, change] of this.draft) if (isUnder(change, target)) this.drop(id);
    // The new keys go first, so that the table is never empty on the way.
    for (const [name, value] of Object.entries(table)) this.put({ path: target.path, key: [...target.key, name], value });
    for (const name of Object.keys(this.tableInFile(project, target.key))) if (!(name in table)) this.put({ path: target.path, key: [...target.key, name], value: null });
    // A key that is drafted again still replaces what it did before.
    for (const [id, base] of bases) if (this.draft.has(id)) this.bases.set(id, base);
    if (isRemovalOvertaken) for (const [id, change] of this.draft) if (isUnder(change, target)) this.bases.set(id, OVERTAKEN);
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
    this.put({ path, key: ["role_slots", slot.index], value: withoutNulls({ ...slot.fields, [field]: value }) });
  }

  addSlot(fields) {
    this.writeSlot(this.newSlot({}), fields);
  }

  // An entry after the last one, which the draft takes once one of its fields is set.
  newSlot(fields) {
    const place = this.livePlace(null);
    let index = 0;
    while (this.entry(place, ["role_slots", index]) || this.draft.has(idOf({ path: place.path, key: ["role_slots", index] }))) index++;
    return { index, isNew: true, fields };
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

  // The entries of one role, in the order in which egregore tries them.
  slotsOf(role) {
    return this.slots().filter(slot => slot.fields.role === role);
  }

  // Puts `fields` in place of what an entry says.
  writeSlot(slot, fields) {
    const { path } = this.livePlace(null);
    if (slot.isNew) return this.put({ path, key: ["role_slots", slot.index], value: withoutNulls(fields) });
    for (const field of new Set([...Object.keys(slot.fields), ...Object.keys(fields)])) this.setSlot(slot, field, fields[field] ?? null);
  }

  // Moves an entry up or down among those of its role.
  moveSlot(slot, by) {
    const entries = this.slotsOf(slot.fields.role);
    const other = entries[entries.findIndex(({ index }) => index === slot.index) + by];
    if (!other) return;
    this.writeSlot(slot, other.fields);
    this.writeSlot(other, slot.fields);
  }

  // Archons -------------------------------------------------------------------

  placedArchons() {
    return this.known().flatMap(place => place.archons);
  }

  // The archons of a place with the new ones, without the removed ones.
  archons(project) {
    const placed = (this.livePlace(project)?.archons ?? []).filter(archon => !this.isRemoved(archon));
    return [...placed, ...this.newArchons().filter(archon => archon.project === project)]
      .map(archon => ({ ...archon, project })).sort((a, b) => a.name < b.name ? -1 : 1);
  }

  isRemoved(archon) {
    const change = this.draft.get(idOf(archon.key.length ? archon : { path: archon.path, text: null }));
    return change !== undefined && changed(change) === null;
  }

  removedArchons() {
    return this.known().flatMap(place => place.archons.filter(archon => this.isRemoved(archon)).map(archon => ({ ...archon, project: place.project })));
  }

  // Where the files of a place's archons are.
  archonsFolder(project) {
    const place = this.livePlace(project);
    return project === null ? `${folderOf(place.path)}/archons` : `${place.root}/.agents/archons`;
  }

  // The archons that only the draft has.
  newArchons() {
    const written = new Set(this.placedArchons().map(archon => archon.path));
    const paths = new Set(this.changes().filter(change => change.key && /\/archons\/[^/]+\.toml$/.test(change.path) && !written.has(change.path)).map(change => change.path));
    return this.known().filter(({ root, project }) => root !== null || project === null).flatMap(({ project }) => {
      const folder = this.archonsFolder(project);
      return [...paths].filter(path => folderOf(path) === folder).map(path => {
        const name = path.slice(folder.length + 1, -5);
        return { name, full_name: fullName(project, name), project, path, key: [], settings: {}, prompt: { path: `${folder}/${name}.md`, text: null }, error: null, isNew: true };
      });
    });
  }

  // Whether a change writes an archon: its settings, its prompt, or what the machine config says about it.
  owns(archon, change) {
    if (change.path === archon.prompt.path || (!archon.key.length && change.path === archon.path)) return true;
    const { path } = this.livePlace(null);
    if (archon.key.length && isUnder(change, archon)) return true;
    if (change.path !== path || !change.key) return false;
    const [table, name] = change.key;
    if (table === "notify") return Boolean(archon.isAeon);
    if (table === "role_slots") return this.slotRole(change) === archon.full_name;
    return (table === "agents" && name === archon.full_name) || (archon.project !== null && startsWith(change.key, ["projects", archon.project, "archons", archon.name]));
  }

  // The role of the entry of `role_slots` that a change writes, moves, or removes.
  slotRole({ key: [table, index], value }) {
    return this.entry(this.livePlace(null), [table, index])?.role ?? value?.role ?? this.draft.get(idOf({ path: this.livePlace(null).path, key: [table, index] }))?.value?.role;
  }

  isArchonChanged(archon) {
    return this.changes().some(change => this.owns(archon, change));
  }

  // A setting of an archon as it is shown. egregore's default stands where the archon's own file sets nothing.
  readArchon(archon, key) {
    const at = { path: archon.path, key: [...archon.key, ...key] };
    const change = this.draft.get(idOf(at));
    const setting = archon.settings[dotted(key)];
    const isCut = key.some((_, i) => i > 0 && this.draft.get(idOf({ ...at, key: at.key.slice(0, -i) }))?.value === null);
    const shown = { ...at, isChanged: change !== undefined || isCut, fromGlobal: false };
    if (change && changed(change) !== null) return { ...shown, value: changed(change), own: true };
    const isWritten = setting?.source === "file";
    if (change || isCut) return { ...shown, value: isWritten || isCut ? null : setting?.value ?? null, own: false };
    return { ...shown, value: setting?.value ?? null, own: isWritten };
  }

  setArchon(archon, key, value) {
    const at = key => ({ path: archon.path, key: [...archon.key, ...key] });
    const table = TABLES_OF_KEYS.find(table => startsWith(key, table));
    if (table) this.keep(at(table));
    this.put({ ...at(key), value });
    if (table && value === null && !this.hasOwnIn(archon, table)) this.removeArchonTable(archon, table);
  }

  hasOwnIn(archon, table) {
    const keys = [...Object.keys(archon.settings).map(steps), ...this.changes().filter(change => isUnder(change, { path: archon.path, key: archon.key })).map(({ key }) => key.slice(archon.key.length))];
    return keys.some(key => key.length > table.length && startsWith(key, table) && this.readArchon(archon, key).own);
  }

  removeArchonTable(archon, table) {
    const at = { path: archon.path, key: [...archon.key, ...table] };
    for (const [id, change] of this.draft) if (isUnder(change, at)) this.draft.delete(id);
    this.put({ ...at, value: null });
  }

  promptOf(archon) {
    return this.text(archon.prompt.path);
  }

  // Drafts the prompt of an archon, and has an archon that names no prompt name it.
  setPrompt(archon, text) {
    const { path } = archon.prompt;
    this.put({ path, text: archon.prompt.text === null && !archon.isNew && !text ? null : text });
    if (this.isPromptNamed(archon)) return;
    if (text && text !== archon.prompt.text) this.namePrompt(archon);
    else this.put({ path: archon.path, key: [...archon.key, "prompt_file"], value: null });
  }

  // Whether the file of an archon says which prompt it reads. egregore gives an archon no other.
  isPromptNamed(archon) {
    return Boolean(archon.isNew) || archon.settings.prompt_file?.source === "file";
  }

  // Whether the prompt that the page shows does not reach the archon, with the draft too.
  isPromptUnused(archon) {
    return !this.isPromptNamed(archon) && Boolean(this.promptOf(archon)) && !this.readArchon(archon, ["prompt_file"]).own;
  }

  namePrompt(archon) {
    const { path } = archon.prompt;
    // A relative path in a table starts at the folder that the daemon runs in.
    this.put({ path: archon.path, key: [...archon.key, "prompt_file"], value: archon.key.length ? path : path.slice(folderOf(path).length + 1) });
  }

  addArchon(project, name) {
    const folder = this.archonsFolder(project);
    const path = `${folder}/${name}.toml`;
    this.put({ path, key: ["harness"], value: "claude" });
    this.put({ path, key: ["prompt_file"], value: `${name}.md` });
    this.put({ path: `${folder}/${name}.md`, text: NEW_PROMPT });
    return fullName(project, name);
  }

  // Drafts the removal of an archon, with everything that names it alone.
  removeArchon(archon) {
    for (const slot of this.slotsOf(archon.full_name).reverse()) this.removeSlot(slot);
    for (const [id, change] of this.draft) if (this.owns(archon, change) && change.key?.[0] !== "role_slots") this.draft.delete(id);
    this.touch();
    if (archon.isNew) return;
    this.put(archon.key.length ? { path: archon.path, key: archon.key, value: null } : { path: archon.path, text: null });
    const { prompt } = archon;
    const isShared = this.placedArchons().some(other => other.full_name !== archon.full_name && other.prompt.path === prompt.path);
    if (prompt.text !== null && !isShared && folderOf(prompt.path) === this.archonsFolder(archon.project)) this.put({ path: prompt.path, text: null });
    this.removeTable(null, ["agents", archon.full_name]);
    if (archon.project !== null) this.removeTable(null, ["projects", archon.project, "archons", archon.name]);
  }

  // The aeon in the shape of an archon. Its table is in the machine config, and its prompt is egregore's own.
  aeon() {
    return { name: "aeon", full_name: "aeon", project: null, path: this.livePlace(null).path, key: ["aeon"], settings: {}, prompt: { path: null, text: null }, error: null, isAeon: true };
  }

  // egregore runs the aeon while its table is there, even an empty one.
  isAeonOn() {
    const { own, value } = this.read(null, ["aeon", "watch_minutes"]);
    return own || (value !== null && !this.isAeonRemoved());
  }

  isAeonRemoved() {
    return this.draft.get(idOf({ path: this.livePlace(null).path, key: ["aeon"] }))?.value === null;
  }

  turnAeonOff() {
    for (const slot of this.slotsOf("aeon").reverse()) this.removeSlot(slot);
    this.removeTable(null, ["aeon"]);
  }

  turnAeonOn() {
    if (!this.isAeonRemoved()) return this.set(null, ["aeon", "watch_minutes"], 15);
    // Its entries of `role_slots` went with the table, and come back with it.
    const { path } = this.livePlace(null);
    const isOff = change => change.path === path && change.value === null && (same(change.key, ["aeon"]) || (change.key?.[0] === "role_slots" && this.slotRole(change) === "aeon"));
    for (const [id, change] of this.draft) if (isOff(change)) this.draft.delete(id);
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

  // Issue templates -----------------------------------------------------------

  // The file that a new issue template called `name` gets.
  issueTemplatePath(project, name) {
    const file = name.replace(/[^\p{L}\p{M}\p{N}_-]+/gu, "-").replace(/^-+|-+$/g, "");
    return file && `${this.place(project).issue_templates.folder}/${file}.md`;
  }

  // Why no issue template can be called `name`, or null.
  refusedIssueTemplate(project, name) {
    const path = this.issueTemplatePath(project, name).toLowerCase();
    if (!path) return "Use at least one letter or number.";
    // The file of a deleted template is there until Save.
    const taken = [...issueTemplatesOf(this.livePlace(project)), ...this.changes()];
    return taken.some(file => file.path.toLowerCase() === path) ? "This name is taken." : null;
  }

  // Drafts an issue template, and returns its path. GitLab names a template after its file, and the other forges list only
  // one whose front matter has a name and a description.
  addIssueTemplate(project, name) {
    const path = this.issueTemplatePath(project, name);
    const quoted = JSON.stringify(name);
    const isNamedByFile = this.value(project, ["forge", "kind"]) === "gitlab";
    this.setText(path, isNamedByFile ? NEW_ISSUE : `---\nname: ${quoted}\nabout: ${quoted}\n---\n\n${NEW_ISSUE}`);
    return path;
  }

  isIssueTemplate(project, path) {
    const place = this.livePlace(project);
    return issueTemplatesOf(place).some(file => file.path === path) || folderOf(path) === place?.issue_templates?.folder;
  }

  // Placeholders --------------------------------------------------------------

  // The placeholders that a person added in a place as the changes leave them, by name.
  placeholders(project) {
    const held = this.livePlace(project)?.placeholders;
    if (!held) return [];
    const edits = this.changes().filter(change => change.path === held.path && change.key);
    const texts = withoutNulls({ ...held.texts, ...Object.fromEntries(edits.map(({ key: [name], value }) => [name, value])) });
    const isEdited = name => edits.some(({ key }) => key[0] === name);
    return Object.keys(texts).sort().map(name => ({ name, text: texts[name], isChanged: isEdited(name) }));
  }

  // Sets the text of a placeholder, or removes the placeholder for null.
  setPlaceholder(project, name, text) {
    this.put({ path: this.livePlace(project).placeholders.path, key: [name], value: text });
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

// The name that egregore gives an archon of a project, which `configPlaces` gives once its file is written.
function fullName(project, name) {
  return project === null ? name : [...project.toLowerCase().split("/"), name].map(escapedPart).join("__");
}

// Normalizes a placeholder name as typed, stripping surrounding whitespace and optional `{{...}}` braces.
export function placeholderName(written) {
  return written.trim().replace(/^\{\{|\}\}$/g, "").trim();
}

// A part of an archon's name, as `escaped_part` in `crates/config/src/project_archons.rs` writes it.
function escapedPart(part) {
  const isPlain = character => /^[a-z0-9-]$/.test(character ?? "");
  const isLiteral = (character, at, all) => isPlain(character) || character === "_" && isPlain(all[at - 1]) && isPlain(all[at + 1]);
  return [...part].map((character, at, all) => isLiteral(character, at, all) ? character : `___${character.codePointAt(0).toString(16)}-`).join("");
}

// The settings under the table at `key` that a place's own file sets.
const writtenUnder = (place, key) =>
  Object.entries(place?.settings ?? {}).filter(([name, { source }]) => source === "file" && name.startsWith(`${dotted(key)}.`));

// The keys that a place's own file sets in the table at `key`, or null for a table that it does not have. An MCP server
// is known by its name alone.
function tableOnDisk(place, key) {
  if (key.at(-2) === "mcp_servers") return place.settings[dotted(key.slice(0, -1))]?.value?.includes(key.at(-1)) ? [] : null;
  const byDefault = same(key.slice(-2), ["watch", "factory"]) ? `${dotted(key)}.events` : SET_WHEN_EMPTY[dotted(key)];
  if (byDefault) return (place.settings[byDefault]?.value ?? null) === null ? null : [];
  const names = writtenUnder(place, key).map(([name]) => name);
  return names.length ? names : null;
}

const withoutNulls = fields => Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== null));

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
  const top = i ? rounded(levels[i - 1].at_least - 0.01) : 1;
  const low = rounded((levels[i + 1].at_least || 0) + 0.01);
  if (low > top) return levels;
  return levels.map((level, j) => j === i ? { ...level, at_least: rounded(Math.min(top, Math.max(low, to))) } : level);
}

// Adds a threshold below the last one above 0.
export function withLevel(levels, result) {
  const low = levels.at(-2)?.at_least ?? 1;
  if (low <= 0.01) return levels;
  const next = Math.max(0.01, Math.min(rounded(low - 0.01), rounded(low * 0.75)));
  return [...levels.slice(0, -1), { at_least: next, result }, levels.at(-1)];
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
