# Files

A page that shows the files in Irori's config folder, to its owners. What it can and can't reach,
and why, is in [docs/specs/files.md](../../docs/specs/files.md).

- `src/rules.rs`: what may be done with each name.
- `src/root.rs`: opens files without leaving the folder, and applies the rules to them.
- `src/kept.rs`: earlier versions and deleted files.
- `src/lib.rs`: the questions the page can ask.
- `app/`: the page. Plain HTML, CSS and JavaScript: there is no build step, so it has no
  `Trunk.toml` and is packed as it is.

```bash
cargo test -p irori-engine-files
```

```bash
node --test extensions/files/tests/logic.test.mjs
```
