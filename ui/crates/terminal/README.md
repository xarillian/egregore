# terminal

The terminal behind egregore's window. `Vt` takes the bytes that a program writes, keeps the screen they describe, and encodes the keys and mouse events that go back.

```text
bytes ─▶ vte (parser) ─▶ Term (escape sequences) ─▶ Grid (rows and history)
                                                        │
             frames, links, search, selection ◀─────────┘
```

## Where the code comes from

| Code | Source | Licence |
| --- | --- | --- |
| `grid/`, `index.rs`, `term/mod.rs`, `term/cell.rs`, `tests/recordings/` | [Alacritty](https://github.com/alacritty/alacritty) at `407c398` | [Apache-2.0](LICENSE-APACHE) |
| The rules in `keys/`, `mouse.rs`, `gesture.rs`, and the word boundaries in `term/bounds.rs` | [Ghostty](https://github.com/ghostty-org/ghostty) at `291fd05` | [MIT](LICENSE-GHOSTTY) |

The copies belong to egregore. Change them like any other code, and do not keep them in step with their sources.

## Known differences

| Behaviour | Here | Ghostty | Alacritty |
| --- | --- | --- | --- |
| `CSI 2 J` on the primary screen | moves the screen into the history | clears in place | moves the screen into the history |
| `SGR 21` | double underline | double underline | ignored |
| Width of emoji sequences | 2 cells for the whole sequence, always (mode 2027 cannot be turned off) | 2 cells, if mode 2027 is on | the sum of the characters |
| Synchronized updates (mode 2026) | the last screen stays up, queries are answered | the last screen stays up, queries are answered | output is buffered |
| A selection when the width changes | cleared | kept | cleared |
| Kitty images | no | yes | no |

The history holds 10,000 lines and has no limit in bytes. At 200 columns a full history takes about 48 MB.

## Tests

```sh
cargo test -p terminal
```

`tests/recordings/` has 45 recorded sessions. Each `.screen` file is the grid that unmodified Alacritty makes of the `.recording` next to it: the size, then each row's text and styled runs. `underline.screen` was edited by hand for `SGR 21`.
