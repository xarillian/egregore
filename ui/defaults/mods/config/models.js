// The models that each menu offers.
import { exec } from "herdr";
import { DEFAULT_JEV } from "./settings.js";

const LATEST = ["fable", "opus", "sonnet", "haiku"];
// The commands that list a harness's own models, and what each line of their output names.
const LISTS = {
  antigravity: { command: ["agy", "models"], named: line => line.match(/^(\S+)\t/)?.[1] },
  pi: { command: ["pi", "--list-models"], named: line => { const [provider, model] = line.trim().split(/\s+/); return provider === "provider" || !model ? undefined : `${provider}/${model}`; } },
};

export class Models {
  constructor(page) {
    this.page = page;
    this.listed = {};
  }

  // Asks each harness once. Without an answer, a menu has the models that the config names, and Other.
  load(cx) {
    for (const [harness, { command: [program, ...args], named }] of Object.entries(LISTS)) {
      cx.spawn(async cx => {
        try {
          const { code, stdout } = await exec(program, args, { timeout: 60000 });
          if (code !== 0) throw Error(`exit code ${code}`);
          this.listed[harness] = stdout.split("\n").map(named).filter(Boolean);
          cx.notify();
        } catch (error) {
          console.warn(`config: ${program} cannot list its models: ${error.message}`);
        }
      });
    }
  }

  // The models of a harness, or the versions of Jev.
  of(source) {
    const { v } = this.page;
    if (source === "jev") {
      const written = v.known().flatMap(({ settings }) => Object.entries(settings)).filter(([key, { value }]) => /(classifier|lint)\.model$/.test(key) && value);
      return [...new Set([DEFAULT_JEV, ...written.map(([, { value }]) => value)])];
    }
    const inSlots = v.slots().filter(slot => slot.fields.harness === source).map(slot => slot.fields.model);
    const named = [v.value(null, ["harnesses", source, "default_model"]), ...inSlots].filter(Boolean);
    const strata = source === "pi" ? v.names(null, ["strata"]) : [];
    return [...new Set([...(source === "claude" ? LATEST : this.listed[source] ?? []), ...strata, ...named])];
  }
}
