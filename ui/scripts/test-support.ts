import { readFile } from "node:fs/promises";
import { steps } from "../defaults/mods/config/values.js";

// Runs a shipped mod file with its imports and exports stripped, and returns the expression `name`.
export async function load(mod: string, file: string, name: string, bindings = {}) {
  const url = new URL("../defaults/mods/" + mod + "/" + file, import.meta.url);
  const source = (await readFile(url, "utf8")).replace(/^import .*;\n/gm, "").replace(/^export (default )?/gm, "");
  return new Function(...Object.keys(bindings), source + "\nreturn " + name)(...Object.values(bindings));
}

// The contrast of two #rrggbb colors, as WCAG defines it.
export function contrast(a: string, b: string) {
  const luminance = (hex: string) => [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map(c => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4)
    .reduce((sum, c, i) => sum + c * [0.2126, 0.7152, 0.0722][i], 0);
  const [low, high] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (high + 0.05) / (low + 0.05);
}

// An element of a mod's render: it keeps its children and the last call of each method.
export class Element {
  nodes: any[] = [];
  calls: Record<string, any[]> = {};
  constructor() {
    const proxy: Element = new Proxy(this, {
      get: (target, key: string) => key in target ? (target as any)[key] : (...args: any[]) => {
        if (key === "child") target.nodes.push(args[0]);
        else if (key === "children") target.nodes.push(...args[0]);
        else if (key === "when") { if (args[0]) args[1](proxy); }
        else target.calls[key] = args;
        return proxy;
      },
    });
    return proxy;
  }
}
export const element = () => new Element();
export function find(root: any, id: string): any {
  if (root?.calls?.id?.[0] === id) return root;
  for (const child of root?.nodes ?? []) {
    const found = find(child, id);
    if (found) return found;
  }
}
export const texts = (node: any): string[] => typeof node === "string" ? [node] : (node?.nodes ?? []).flatMap(texts);

type Schema = Record<string, any>;

// Every setting that a schema documents, by dotted key. `<name>` stands for a name that the operator picks, and `[]`
// for an entry of a list of tables.
function schemaKeys(root: Schema) {
  const found = new Set<string>();
  const walk = (node: Schema, key: string) => {
    const at = node.$ref ? root.$defs[node.$ref.split("/").pop()] : node;
    const parts = [at, ...["anyOf", "oneOf", "allOf"].flatMap(name => at[name] ?? [])];
    let isTable = false;
    const into = (child: unknown, next: string) => {
      if (typeof child !== "object" || child === null) return;
      isTable = true;
      walk(child, next);
    };
    for (const part of parts) {
      if (part !== at && part.$ref) into(part, key);
      for (const [name, child] of Object.entries(part.properties ?? {})) into(child, key ? `${key}.${name}` : name);
      if (Object.keys(part.additionalProperties ?? {}).length) into(part.additionalProperties, `${key}.<name>`);
      const items = part.items?.$ref ? root.$defs[part.items.$ref.split("/").pop()] : part.items;
      if (items?.properties) into(items, `${key}[]`);
    }
    if (!isTable) found.add(key);
  };
  walk(root, "");
  return found;
}

export const source = (path: string) => Bun.file(new URL(`../../${path}`, import.meta.url));
export const schema = async (name: string) => schemaKeys(await source(`schemas/${name}.schema.json`).json());

// The schema's name for a key that the page draws.
export const named = (keys: Set<string>, key: string) => [...keys].find(name => {
  const [wanted, given] = [name.replaceAll("[]", ".[]").split("."), steps(key)];
  return wanted.length === given.length && wanted.every((part, i) => part === given[i] || part === "<name>" || part === "[]");
});
