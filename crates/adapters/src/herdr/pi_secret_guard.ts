// Sends each tool call of a pi agent egregore launched to `egregore hook pi secrets`, and blocks the call when the
// guard refuses it, fails, or cannot run. The payload goes on stdin, so a secret in it never shows in `ps`.
import { spawn } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

type GuardResult = { status: number | null; stderr: string; error?: Error };

// Runs the guard without blocking pi's event loop, so the session stays responsive while a call is checked.
function runGuard(bin: string, payload: string): Promise<GuardResult> {
	return new Promise((resolve) => {
		const child = spawn(bin, ["hook", "pi", "secrets"], { timeout: 30_000 });
		let stderr = "";
		child.stderr.on("data", (chunk) => {
			stderr += chunk;
		});
		child.on("error", (error) => resolve({ status: null, stderr, error }));
		child.on("close", (status) => resolve({ status, stderr }));
		child.stdin.on("error", () => {});
		child.stdin.end(payload);
	});
}

export default function (pi: ExtensionAPI) {
	pi.registerFlag("egregore-bin", {
		description: "Path to the egregore binary that checks each tool call for secrets",
		type: "string",
	});

	pi.on("tool_call", async (event, ctx) => {
		const bin = pi.getFlag("egregore-bin");
		if (typeof bin !== "string" || bin === "") {
			return { block: true, reason: "Refused by the secret guard: no --egregore-bin was given, so this call cannot be checked." };
		}
		const payload = JSON.stringify({ tool_name: event.toolName, tool_input: event.input, cwd: ctx.cwd });
		const guard = await runGuard(bin, payload);
		if (guard.error !== undefined || guard.status !== 0) {
			const why = guard.error?.message ?? `exit ${guard.status}`;
			const reason = guard.stderr.trim() || `Refused by the secret guard: it could not run (${why}).`;
			return { block: true, reason };
		}
		return undefined;
	});
}
