// Reads and answers decisions through the egregore CLI, so the panes show exactly what the ledger holds and never
// open the SQLite file themselves.

import { exec } from "herdr";

let program = "egregore";

// Runs the egregore that opened the pane, which may not be the one on PATH.
export function useProgram(path) {
  if (path) program = path;
}

async function egregore(args) {
  const out = await exec(program, args, { timeout: 60000 });
  if (out.code !== 0) throw new Error((out.stderr || out.stdout).trim() || `egregore ${args[0]} exited with ${out.code}`);
  return out.stdout;
}

async function json(args) {
  return JSON.parse(await egregore(args));
}

export async function pendingDecisions() {
  return json(["decision", "list", "--format", "json"]);
}

export async function answeredDecisions(find) {
  return json(["decision", "history", "--format", "json", ...(find ? ["--find", find] : [])]);
}

export async function pendingSpecs() {
  return json(["spec", "pending", "--format", "json"]);
}

export function answer(id, text) {
  return egregore(["decision", "answer", String(id), "--", text]);
}

export function judge(id, approve, note) {
  return egregore(["decision", "answer", String(id), "--verdict", approve ? "approve" : "refuse", ...(note ? ["--", note] : [])]);
}
