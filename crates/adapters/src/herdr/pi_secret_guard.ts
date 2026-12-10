// Sends each tool call of a pi agent egregore launched to `egregore hook pi secrets`, and blocks the call when the
// guard refuses it, fails, or cannot run. The payload goes on stdin, so a secret in it never shows in `ps`.
import { spawnSync } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	pi.registerFlag("egregore-bin", {
		description: "Path to the egregore binary that checks each tool call for secrets",
		type: "string",
	});

	pi.on("tool_call", (event, ctx) => {
		const bin = pi.getFlag("egregore-bin");
		if (typeof bin !== "string" || bin === "") {
			return { block: true, reason: "Refused by the secret guard: no --egregore-bin was given, so this call cannot be checked." };
		}
		const payload = JSON.stringify({ tool_name: event.toolName, tool_input: event.input, cwd: ctx.cwd });
		const guard = spawnSync(bin, ["hook", "pi", "secrets"], { input: payload, encoding: "utf8", timeout: 30_000 });
		if (guard.error !== undefined || guard.status !== 0) {
			const why = guard.error?.message ?? `exit ${guard.status ?? guard.signal}`;
			const reason = guard.stderr?.trim() || `Refused by the secret guard: it could not run (${why}).`;
			return { block: true, reason };
		}
		return undefined;
	});
}
