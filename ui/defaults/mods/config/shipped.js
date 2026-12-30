// What egregore ships: its prompts, its skills, and its templates.
import { prompts } from "egregore";

let known = null;

// Returns `prompts()`, read once because it is long and never changes.
export function shipped() {
  known ??= prompts();
  return known;
}
