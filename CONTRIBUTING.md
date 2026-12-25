# Contributing

Irori runs the home, so a change has to be one a reviewer can read and trust. This page covers
what that takes. Vulnerabilities go through [SECURITY.md](SECURITY.md), not a pull request.

## One change per pull request

- A pull request does one thing: a fix, a feature or a refactor, not a mix. If you find
  something else on the way, open an issue or a second pull request for it.
- Say what changed and why in plain words, and link the issue it fixes ("Closes #N", or
  "Part of #N" when it fixes only part).
- A bug fix comes with a test that fails without the fix. Say so in the description.

## Build from source

Needs stable Rust (pinned in `rust-toolchain.toml`):

```sh
rustup target add wasm32-unknown-unknown   # once: what the UI compiles to
cargo install trunk --locked               # once: builds the UI
cargo xtask install                        # build the UI and install `irori`
```

`cargo xtask install` copies the binary rather than linking to the checkout, so **run it again
after pulling or changing anything**. `irori version` and the Settings page show the commit it
was built from, with `-modified` if the tree had uncommitted changes. A build at a release tag
reports that version; any other build is the next release's development build, such as
`0.7.0-dev`.

To run from the checkout without installing, put the same commands after `cargo run --`:

```sh
cargo run -- run                                # http://127.0.0.1:8480
cargo run -- run --log-level debug              # log every device and state change
cargo run --no-default-features -- run          # barebones: no web UI, no assistant
```

The web UI is a separate wasm crate, so `cargo build` alone needs no wasm toolchain and serves a
placeholder page at `/`. `cargo xtask ui` builds the UI without installing. To work on the UI
with live reload, see [crates/irori-ui/README.md](crates/irori-ui/README.md). Release binaries
always include it.

### Try it in a Pi-like container

`dev/pi` runs Irori in a Raspberry Pi-like `linux/arm64` Debian container. It is the way to try a
pull request on a Mac before approving it:

```sh
dev/pi up                             # http://127.0.0.1:8480
dev/pi review <pr-number>             # check out, check, run, smoke test
```

See [dev/README.md](dev/README.md).

### Static binary for a Raspberry Pi

```sh
cargo install cargo-zigbuild          # also needs zig on PATH
rustup target add aarch64-unknown-linux-musl
cargo zigbuild --release -p irori --target aarch64-unknown-linux-musl
scp target/aarch64-unknown-linux-musl/release/irori pi@raspberrypi.local:
ssh pi@raspberrypi.local ./irori serve --bind 0.0.0.0:8480 --allow-unauthenticated-lan
```

## Checks

Run this list before asking for a review, and `cargo xtask ui` if you changed the web page. CI
runs the same checks on every pull request.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo clippy --locked -p irori --no-default-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features
cargo test --locked -p irori --no-default-features
cargo xtask check-deps                # crate dependency rules, ROADMAP §2.1
cargo xtask check-docs                # the docs' default-feature claims match the manifest
cargo xtask schemas --check           # schemas/ matches irori-types (run without --check to update)
```

`dev/pi check` runs exactly this list on Linux arm64 in Docker. CI also checks the shell scripts
with `bash -n`, and in a job of its own formats, lints, tests and builds the web UI
(`cargo xtask ui`) and checks its download size against a budget. That job needs `trunk`, which
the Pi container doesn't carry, so run `cargo xtask ui` on the host after changing the UI.

If you changed the Android app, run `./gradlew build` in `android/` ([android/README.md](android/README.md)).

CI runs on every pull request and every push to `main`. It also builds `x86_64` and `aarch64`
musl binaries, smoke-tests the `aarch64` one under QEMU, and uploads them as workflow artifacts.

Never weaken a check to make a change pass:

- don't delete, `#[ignore]` or loosen an existing test or assertion;
- don't add `#[allow(...)]` to quiet a clippy warning;
- don't drop or relax a CI step or budget (the UI size limit, `-D warnings`, `--locked`).

If a test or budget really is wrong, change it in its own commit and say why in the
description, so the reviewer decides on it separately.

## Layout

```
assets/        brand: logo marks, banner, favicon, social card (see assets/README.md)
docs/specs/    specifications: entities, extensions, protocols, config, flows, access, api, cli, …
schemas/       JSON Schemas generated from irori-types (`cargo xtask schemas`)
fixtures/      golden examples, valid and invalid, checked by the tests
crates/        irori-types, irori-core, irori-protocol, irori-rules, irori-recorder,
               irori-config, irori-client, irori-cloud, irori-forecast, irori-flow-types,
               irori-flows, irori-ha-discovery, irori-helpers, irori-node-runtime, irori-ui-kit,
               irori (the binary), and irori-ui
               (the Leptos web UI: wasm, built by `cargo xtask ui`, outside the workspace)
extensions/    first-party extensions: automations, demo, and protocols/{airgradient, bambu,
               cast, cloudflared, echonet, esphome, forecast_solar, homeassistant, matter, met_no,
               mqtt, onvif, petkit, switchbot, tplink, tuya, zigbee}
android/       the Android app: Irori's page full screen, at home and away (Kotlin, its own build)
demo/          the web UI with its server faked in the browser (`cargo xtask demo`)
extras/        irori-assist (providers and prompts; the control plane is in the default build, weights are not)
xtask/         repository automation (`cargo xtask …`)
```

## Listing an extension from another author

[extensions/community.toml](extensions/community.toml) lists extensions that are not official, for
the Extensions page to show. **It does not accept entries yet:** it opens when Irori enforces
the network, file and device access that an extension declares (part of ROADMAP C26), and a test fails
if an entry is added before that. Until then, an extension is installed by its address.

When it opens, a pull request adds or changes one entry and nothing else. The fields are in
[docs/specs/extensions.md](docs/specs/extensions.md) §3.1. To try the entry first, start Irori with
`IRORI_COMMUNITY_LIST=<your file>`. The reviewer checks that:

- the repository is public, holds the source of this version, and has the licence the entry says;
- the packages are on the releases page, and each SHA-256 is that package's;
- `full_access`, `expose` and `network` say the same as `[permissions]` in the manifest, and the
  extension needs them for what it does;
- the id and the name are not those of an official extension, or easy to mistake for one;
- the person who opened the pull request is the author, or has the author's agreement.

This is a review of the entry, not of the code, and the page says so. An entry whose extension turns
out to be harmful, or is no longer available, is removed.

## AI-assisted work

AI-assisted contributions are welcome. You remain the author and bear the responsibility of the change. Large amounts of
generated code that nobody has checked will be closed. The rules above apply the same way:
an assistant doesn't get to skip or weaken a test either.

## License

Contributions are accepted under the project's license, Apache-2.0 ([LICENSE](LICENSE)).
