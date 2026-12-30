import { checkApiCompatibility, loadRepoApi, type CompatReport } from "./api-lock";

/** The declarations of every module that the version of the mod API covers. */
export interface ModApi {
  kit: string;
  host: { herdr: string; egregore: string };
}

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
  const from = apiVersion(released.host.egregore);
  const to = apiVersion(current.host.egregore);
  if (to === from) return checkApiCompatibility(released.kit, released.host, current.kit, current.host);
  if (to === from + 1) return { ok: true, failures: [] };
  const message = `the released version is ${from}, so the current one is ${from} or ${from + 1}, not ${to}`;
  return { ok: false, failures: [{ target: "apiVersion", message }] };
}

/** Returns the released declarations of this repository and the current ones. */
export function loadModApis(): { released: ModApi; current: ModApi } {
  const api = loadRepoApi();
  return {
    released: { kit: api.releasedKit, host: { herdr: api.releasedHerdr, egregore: api.releasedEgregore } },
    current: { kit: api.currentKit, host: { herdr: api.currentHerdr, egregore: api.currentEgregore } },
  };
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
  const { released, current } = loadModApis();
  const report = checkApiVersion(released, current);
  if (!report.ok) {
    console.error(describeBreak(report));
    process.exit(1);
  }
}
