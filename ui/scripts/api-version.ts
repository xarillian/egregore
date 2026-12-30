import { checkApiCompatibility, loadRepoApi, type CompatReport, type ModApi } from "./api-lock";

/** Returns the version that the declarations of the `egregore` module give. */
export function apiVersion(egregoreDts: string): number {
  const version = /^export function apiVersion\(\): (\d+);$/m.exec(egregoreDts)?.[1];
  if (version === undefined) throw new Error("egregore.d.ts does not declare `export function apiVersion(): N;`");
  return Number(version);
}

/**
 * Checks that `current` breaks nothing in `released`, unless it has the next version. The next version needs no type
 * break, because a function that keeps its type and changes its meaning raises the version too.
 */
export function checkApiVersion(released: ModApi, current: ModApi): CompatReport {
  const from = apiVersion(released.egregore);
  const to = apiVersion(current.egregore);
  if (to === from) {
    // The type check takes almost 4 GB of memory.
    if (Bun.deepEquals(released, current)) return { ok: true, failures: [] };
    return checkApiCompatibility(released.kit, hostOf(released), current.kit, hostOf(current));
  }
  if (to === from + 1) return { ok: true, failures: [] };
  const message = `the released version is ${from}, so the current one is ${from} or ${from + 1}, not ${to}`;
  return { ok: false, failures: [{ target: "apiVersion", message }] };
}

function hostOf({ herdr, egregore }: ModApi) {
  return { herdr, egregore };
}

/** Returns what a failed check prints. */
export function describeBreak(report: CompatReport): string {
  const details = report.failures.map((failure) => `  - ${failure.target}: ${failure.message}`).join("\n");
  return (
    `The mod API breaks api/released/ without a new version:\n${details}\n\n` +
    `This breaks people's mods. Do one of these:\n` +
    `  - Keep the old declaration, and mark it \`@deprecated\` if something replaces it.\n` +
    `  - Raise the version by the steps under "Compatibility" in ui/AGENTS.md.\n`
  );
}

if (import.meta.main) {
  const { released, current } = loadRepoApi();
  const report = checkApiVersion(released, current);
  if (!report.ok) {
    console.error(describeBreak(report));
    process.exit(1);
  }
}
