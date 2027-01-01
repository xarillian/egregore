# The window

`egregore-ui` is a native GPUI client of [herdr-core](https://github.com/herdrdev/herdr-core), forked from Herdr's desktop app. It is a Cargo workspace of its own. The repository's `AGENTS.md` applies here too, except for the workspace lints.

## Compatibility

Herdr and egregore share each machine's `herdr-app` document in herdr-core, which holds the spaces, tabs, and splits. An unmodified Herdr must still parse what egregore writes there.

The mod API is `gpui-kit.d.ts`, `defaults/herdr.d.ts`, and `defaults/egregore.d.ts`. Mods still import the module `herdr`, so that mods written for Herdr load here. A function that egregore adds for mods goes in the module `egregore`, never in `herdr`, so that it cannot collide with what Herdr adds there.

### Versions of the mod API

One whole number covers all three files. `apiVersion()` declares it, `MOD_API_VERSION` in `src/mods/api_version.rs` is what the window enforces, and the window supports only that version.

The declarations are locked in `api/`, and the ones of the current version in `api/released/`. The tests hold both to these rules:

- `api/` and `api/released/` match the declarations. After any change to them, run `cargo xtask ui api --bless` (needs Bun).
- A removed or changed declaration needs the next version. Without it, `cargo xtask ui mods` fails and `--bless` records nothing. Widening a type that a function returns is a break too, such as a new word in `polling`.

No test sees a function that keeps its type and changes its meaning. That needs the next version too. An added or deprecated function does not.

To deprecate a function:

1. Put ``/** @deprecated Use `newName` from "egregore". */`` directly above its `export function` or `export const`. The text starts with "Use" and names the replacement.
2. Keep the function registered and working.
3. List it in `defaults/mod-api-changelog.md` under **Deprecated** of the current version.

To raise the version:

1. Change `MOD_API_VERSION`, `apiVersion(): N` in `defaults/egregore.d.ts`, and `api_version` in every `defaults/mods/*/mod.json`.
2. Remove the functions that were deprecated.
3. Add a `## Version N` entry at the top of `defaults/mod-api-changelog.md`, with **Removed**, **Changed**, and **Deprecated** lists that name what to use instead.
4. Update the `api_version` that `defaults/AGENTS.md` and `src/SKILL.md` tell authors to set.
5. Run `cargo xtask ui api --bless`.

To change a function that the same branch added, restore `api/released/` from the base branch, then run `--bless` again.

Until `epic/agentic-ide` merges into `main`, nobody has version 1 of the module `egregore`. A branch that has to break a function of that module keeps version 1 and says so in its pull request. From the repository root, it runs this command instead of `--bless`, which records the declarations without the check. The exception does not cover `herdr` and `gpui-kit`, so check that the diff of their files in `api/released/` breaks nothing. Remove this paragraph when the epic merges.

```sh
cargo test --manifest-path ui/Cargo.toml --locked --test api_lock bless_api_baseline -- --ignored
```

## What belongs in the app

The app's core (the model, the shared document, commands, and mod APIs) stays small. A feature belongs in a mod unless one of these holds:

1. The app itself acts on it: it changes what the app does, not only how something looks.
2. Only the app can see it, such as a change that happens while no mod is watching.
3. A mod cannot do it correctly, even with care.

## Guides to keep current

- `src/SKILL.md` is what `egregore-ui --skill` prints. Update it with agent-facing behavior.
- `defaults/AGENTS.md` is written into `~/.config/egregore-ui` on every start, and is how agents learn what the window can do. A change to a command, setting, layout or mod feature, or file updates it in the same commit. `cargo xtask ui check` tests that it names every command and `settings.json` key.
- `docs/commands.md` is generated. Run `cargo xtask ui docs` after changing a command.

## Text

New text that the window shows goes in `defaults/locales/en-US/<mod>.ftl`, and the mod draws it with `message(id, values)`. Start each ID with the name of the mod. Use Fluent's selectors for plurals, never code. List a new file in `SHIPPED` in `src/messages.rs`.

## What ships in the box

`defaults/` is built into the app: mods, `layouts/*.json`, `keys.json` (Linux, Windows) and `keys.macos.json`. Shipped layouts and mods are replaced on start, and edited versions are moved to personal copies. `keys.json` is installed when missing. A file that matches an earlier shipped original byte for byte is upgraded, and an edited one is never replaced. Keep originals in `src/keys/shipped/` when changing defaults.

## Platform differences

Gate per OS only where the OS behaves differently. A one-line `cfg!(windows)` next to the quirk is fine, with a comment saying why. Anything bigger goes behind one small module per concern. Give the quirk a test on its platform.

## Running it

Never run a bare `target/*/egregore-ui` on a machine where you also use the app without `EGREGORE_UI_HOME` pointing at a scratch home: it opens a second window on your real setup. Subcommands and `--help` only talk. Never stop, signal, or restart someone else's app or core.

On Linux, test changes in the sandbox: `scripts/sandbox up`, then `do <command> [json]`, `status`, `shot` (screenshot), `move|click|drag` (pointer input, window px), `type`, `key <keysym> [Control_L ...]`, `hc ...`, `restart`, `down`. It has its own core, home, and headless display under `/var/tmp/egregore-ui-sandbox`, so nothing pops up on your screen. Never fake input on a real display.
