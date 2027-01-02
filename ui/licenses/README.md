# Release notices

`THIRD-PARTY-NOTICES` ships with every release beside `LICENSE`. It includes Cargo licenses for the resolved graph on every platform (including build/dev dependencies), plus the native code, fonts and icons in `inventory.json`. Unused optional packages left in Cargo.lock are not linked into the app.

Install [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3 and [Bun](https://bun.sh), then run:

```sh
cargo install --locked cargo-about --version 0.9.3 --features cli
cargo xtask ui notices
```

`CARGO_ABOUT` can point to a separately installed cargo-about binary. Generation uses the locked graph and full upstream license texts. Review warnings and the diff, especially copyright notices. Don't add blanket license overrides to get a dependency through.

`cargo test --locked --test notices` checks that the notices match Cargo.lock and the recorded inputs, and contain every inventoried license in full. New dependencies fail that check until the notices are regenerated. New bundled components also need an inventory entry and their exact upstream notices. The lockfile fingerprint covers each third-party package's name, version, source and checksum, including path packages outside the workspace, but excludes workspace packages. The manifest fingerprint also excludes `[package].version`, so release version bumps don't invalidate notices. This is a freshness check, not a substitute for reviewing licenses.

The copies here come from the sources pinned in `inventory.json`. The core is downloaded separately and ships its own notices.

Cargo-about covers Herdr's patched GPUI crates as part of the Cargo graph.
