import { execFile } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

/** Pi has no shell hooks, so this extension runs the `mending` hook when a tool call fails. */
export default function (pi: ExtensionAPI) {
	pi.on("tool_result", async (event) => {
		if (!event.isError) return undefined;
		const nudge = await mendingNudge();
		if (nudge === "") return undefined;
		const content = [...event.content, { type: "text" as const, text: nudge }];
		// Pi drops the structured content from a reply that replaces only the content.
		return { content, structuredContent: event.structuredContent };
	});
}

/** Resolve to the hook's output, or to an empty string when it cannot run, so the agent still gets the tool's error. */
function mendingNudge(): Promise<string> {
	return new Promise((resolve) => {
		const child = execFile("egregore", ["hook", "pi", "mending"], (error, printed) => resolve(error ? "" : printed.trim()));
		child.stdin?.on("error", () => {});
		child.stdin?.end();
	});
}
