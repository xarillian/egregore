// Sets the terminal title of a pi agent egregore launched to its heading, such as "(#86) <issue title>".
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	pi.registerFlag("egregore-heading", {
		description: "Terminal title of an agent egregore launched",
		type: "string",
	});

	const showHeading = (ctx: ExtensionContext) => {
		const heading = pi.getFlag("egregore-heading");
		if (typeof heading === "string" && heading !== "") {
			ctx.ui.setTitle(heading);
		}
	};

	// Pi writes its own title once session_start handlers return, so wait for that before writing the heading.
	pi.on("session_start", (_event, ctx) => {
		setTimeout(() => showHeading(ctx), 0);
	});
	// Pi writes its own title again on a rename, before extensions hear of it.
	pi.on("session_info_changed", (_event, ctx) => showHeading(ctx));
}
