// Runs egregore's hooks in a pi agent that egregore launched: `start` when the session starts, `guard` before each
// edit or write, `secrets` before each tool call, `filter` after each bash command, and `stop` when the agent
// finishes. With `--egregore-compact-at`, compacts the session after any completed turn whose context reaches that
// many tokens. `--egregore-hooks` names the hooks the agent's role runs. `start` and `secrets` also report the session's
// transcript to the daemon. Each payload goes on stdin, so a secret in a tool call never appears in `ps`.
import { spawn } from "node:child_process";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

type HookResult = { status: number | null; stdout: string; stderr: string; error?: Error };

/** The exit status `egregore hook` uses to refuse. */
const REFUSED = 2;

/** pi tools that write a file, whose path the guard checks against `.agents/guardrails`. */
const EDIT_TOOLS = new Set(["edit", "write"]);

/** Milliseconds to wait for `stop`, which runs the project's `verify_cmd`, such as a whole test suite. */
const STOP_TIMEOUT_MS = 1_800_000;

/** Tokens the context must grow by after a failed compaction before the extension tries again. */
const COMPACT_RETRY_TOKENS = 40_000;
// Runs a hook without blocking pi's event loop, so the session stays responsive while it runs.
function runHook(bin: string, event: string, payload: string, timeout = 30_000): Promise<HookResult> {
	return new Promise((resolve) => {
		const child = spawn(bin, ["hook", "pi", event], { timeout });
		let stdout = "";
		let stderr = "";
		// Decode as one stream, so a character split across two chunks stays whole.
		child.stdout.setEncoding("utf8");
		child.stderr.setEncoding("utf8");
		child.stdout.on("data", (chunk) => {
			stdout += chunk;
		});
		child.stderr.on("data", (chunk) => {
			stderr += chunk;
		});
		child.on("error", (error) => resolve({ status: null, stdout, stderr, error }));
		child.on("close", (status) => resolve({ status, stdout, stderr }));
		child.stdin.on("error", () => {});
		child.stdin.end(payload);
	});
}

// Names the session in Claude Code's fields. `JSON.stringify` leaves out the path of a session that pi does not save.
function sessionFields(ctx: ExtensionContext): { session_id: string; transcript_path: string | undefined } {
	return { session_id: ctx.sessionManager.getSessionId(), transcript_path: ctx.sessionManager.getSessionFile() };
}

function failure(hook: string, result: HookResult): string {
	const why = result.error?.message ?? `exit ${result.status}`;
	return result.stderr.trim() || `Refused by egregore's ${hook} hook: it could not run (${why}).`;
}

export default function (pi: ExtensionAPI) {
	pi.registerFlag("egregore-bin", {
		description: "Path to the egregore binary that runs egregore's hooks",
		type: "string",
	});
	pi.registerFlag("egregore-hooks", {
		description: "Comma-separated egregore hooks this agent runs, or every hook when absent",
		type: "string",
	});
	pi.registerFlag("egregore-compact-at", {
		description: "Context tokens at which this extension compacts the session, or never when absent",
		type: "string",
	});
	const runs = (hook: string): boolean => {
		const hooks = pi.getFlag("egregore-hooks");
		return typeof hooks !== "string" || hooks.split(",").includes(hook);
	};
	const egregore = (): string | undefined => {
		const bin = pi.getFlag("egregore-bin");
		return typeof bin === "string" && bin !== "" ? bin : undefined;
	};
	// Set once `stop` sends the agent back, so the next stop lets it finish, as Claude Code's `stop_hook_active` does.
	let sentBack = false;
	// True while a compaction this extension requested is in flight, which tells its failure from a manual `/compact`.
	let compacting = false;
	let compactRetryAt = 0;

	pi.on("session_start", async (_event, ctx) => {
		const bin = egregore();
		if (bin === undefined || !runs("start")) {
			return;
		}
		const start = await runHook(bin, "start", JSON.stringify({ cwd: ctx.cwd, ...sessionFields(ctx) }));
		if (start.status !== 0) {
			ctx.ui.notify(failure("start", start), "error");
		}
	});

	pi.on("tool_call", async (event, ctx) => {
		const bin = egregore();
		if (bin === undefined) {
			return { block: true, reason: "Refused by the secret guard: no --egregore-bin was given, so this call cannot be checked." };
		}
		// Await the guard before the secret guard, so an edit to a guarded path is refused for that reason first.
		if (EDIT_TOOLS.has(event.toolName) && runs("guard")) {
			const path = (event.input as { path?: string }).path;
			const guard = await runHook(bin, "guard", JSON.stringify({ path, cwd: ctx.cwd }));
			if (guard.status !== 0) {
				return { block: true, reason: failure("guard", guard) };
			}
		}
		if (!runs("secrets")) {
			return undefined;
		}
		const payload = JSON.stringify({
			tool_name: event.toolName,
			tool_input: event.input,
			cwd: ctx.cwd,
			...sessionFields(ctx),
		});
		const secrets = await runHook(bin, "secrets", payload);
		if (secrets.error !== undefined || secrets.status !== 0) {
			const why = secrets.error?.message ?? `exit ${secrets.status}`;
			return { block: true, reason: secrets.stderr.trim() || `Refused by the secret guard: it could not run (${why}).` };
		}
		return undefined;
	});

	// Replace a bash command's text with the filtered copy `filter` prints, keeping any image after it. An empty reply or
	// a failure keeps the original, since a filter that cannot run must not cost the agent its result.
	pi.on("tool_result", async (event, ctx) => {
		const bin = egregore();
		if (event.toolName !== "bash" || bin === undefined || !runs("filter")) {
			return undefined;
		}
		const output = event.content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n");
		const command = (event.input as { command?: string }).command;
		const payload = JSON.stringify({ tool_name: event.toolName, command, output, cwd: ctx.cwd });
		const filter = await runHook(bin, "filter", payload);
		if (filter.error !== undefined || filter.status !== 0 || filter.stdout === "") {
			return undefined;
		}
		const images = event.content.filter((block) => block.type !== "text");
		return { content: [{ type: "text" as const, text: filter.stdout }, ...images] };
	});

	// A message this extension sends back arrives as input too, and must not reset the flag it set.
	pi.on("input", async (event) => {
		if (event.source !== "extension") {
			sentBack = false;
		}
	});

	pi.on("turn_end", async (event, ctx) => {
		if (compacting || event.outcome !== "completed") {
			return;
		}
		const flag = pi.getFlag("egregore-compact-at");
		const limit = typeof flag === "string" ? Number(flag) : Number.NaN;
		const usage = ctx.getContextUsage();
		const threshold = Math.max(limit, compactRetryAt);
		if (Number.isNaN(limit) || usage === undefined || usage.tokens === null || usage.tokens < threshold) {
			return;
		}
		compacting = true;
		compactRetryAt = usage.tokens + COMPACT_RETRY_TOKENS;
		ctx.compact({
			onComplete: () => {
				compacting = false;
				compactRetryAt = 0;
				pi.sendUserMessage(`Context was compacted at the ${limit} token limit. Continue your task.`);
			},
		});
	});

	// Compaction aborts the turn it interrupts, so an agent whose compaction fails stays idle until a message arrives.
	// An operator who cancels the compaction keeps the agent stopped.
	pi.on("session_compact_failed", async (event, ctx) => {
		if (!compacting) {
			return;
		}
		compacting = false;
		if (event.aborted) {
			return;
		}
		ctx.ui.notify(event.errorMessage ?? "Compaction failed", "error");
		pi.sendUserMessage("Compacting the context failed. Continue your task.");
	});

	// pi emits this once no retry or queued message remains, and skips it for an aborted run.
	pi.on("agent_before_settle", async (event, ctx) => {
		if (event.outcome !== "completed") {
			return undefined;
		}
		const bin = egregore();
		if (bin === undefined || sentBack || !runs("stop")) {
			sentBack = false;
			return undefined;
		}
		const stop = await runHook(bin, "stop", JSON.stringify({ cwd: ctx.cwd }), STOP_TIMEOUT_MS);
		if (stop.status === REFUSED) {
			sentBack = true;
			const refusal = {
				type: "custom_message" as const,
				customType: "egregore-stop",
				content: stop.stderr.trim(),
				display: true,
			};
			return { entries: [...event.entries, refusal], continue: true };
		}
		if (stop.status !== 0) {
			ctx.ui.notify(failure("stop", stop), "error");
		}
		return undefined;
	});
}
