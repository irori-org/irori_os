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

If you changed `irori-types`, `irori-protocol` or how packages are installed, check that an
extension from another repository still works. CI does this as well:

```sh
export IRORI_SOURCE="$PWD"                                # build it against this checkout
templates/extension/scripts/cargo.sh test
templates/extension/scripts/package.sh                    # writes templates/extension/dist/
cargo build -p irori
templates/extension/scripts/smoke.sh target/debug/irori templates/extension/dist/*.tar.gz
```

If you changed `irori-types` or `irori-protocol`, which extensions outside this repository build
against, run these too. CI runs both in a job of its own:

```sh
cargo xtask check-crates              # an extension outside the workspace builds against them
cargo xtask check-crate-changes       # nothing breaks compared with the version on crates.io
```

The second one needs `cargo install cargo-semver-checks@0.52.0 --locked`. CI runs it with
Rust 1.98.1. If it can't read your newer Rust's documentation format, put
`RUSTUP_TOOLCHAIN=1.98.1` in front of the command.

If you changed a dependency, check each `Cargo.lock` you touched for known vulnerabilities, with
`cargo install cargo-deny@0.22.3 --locked`. CI does it for all of them, and [deny.toml](deny.toml)
lists the exceptions and why:

```sh
cargo deny --manifest-path Cargo.toml --config deny.toml check advisories sources
```

If you changed the Android app, run `./gradlew build` in `android/` ([android/README.md](android/README.md)).

CI runs on every pull request and every push to `main`. A pull request skips the jobs its files
can't affect (`.github/scripts/ci-lanes.py`). CI also builds `x86_64` and `aarch64`
musl binaries, smoke-tests the `aarch64` one under QEMU, and uploads them as workflow artifacts.

### Changing a locked version

The Zigbee, Matter and Eufy extensions install a program from npm. Their `npm/` folder has a
lockfile, so every home gets the same packages. To change the program's version, for example of
Zigbee2MQTT:

1. Change the version in `extensions/protocols/zigbee/npm/package.json` and `DEFAULT_VERSION` in
   `src/provision.rs` (`src/server.rs` for Matter, `VERSION` in `src/install.rs` for Eufy).
2. In the `npm/` folder, run `corepack pnpm install --lockfile-only`. Commit the three files.
3. In a copy of that folder, run `corepack pnpm install --frozen-lockfile`. If pnpm names a package
   with a build script that is not decided yet, add it to `allow_builds` or `decline_builds` in the
   code and to `pnpm-workspace.yaml`.
4. Check the licences and the build scripts of the new packages in the lockfile's diff, and the
   version in the extension's README.

The extension's tests fail if the lockfile is for another version, or if a package in it has no
checksum. To change the version of pnpm itself, run `corepack use pnpm@<version>` in the folder.

### The install files

The version in the install files needs no change after a release. The release workflow adds a
`compose.yaml` that names the new image to each release, and the docs link to the newest one. The
file in this repository says `latest`. If the workflow's `image` or `compose` job fails, run it
again: until then the newest release has no `compose.yaml` and the docs' download fails. Once the
image exists, you can also add the file by hand:

```sh
GH_REPO=irori-org/irori_os .github/scripts/attach-compose.sh v1.10.0
```

The Home Assistant app's version is set by hand, in the app's own repository
([install/home-assistant/README.md](install/home-assistant/README.md)).

### The extension crates' version

`irori-types` and `irori-protocol` share one version, separate from Irori's. If
`check-crate-changes` says a change breaks the published interface:

1. Raise the version in both crates' `Cargo.toml` and in the root `Cargo.toml`: from `0.1.x` to
   `0.2.0`. Below 1.0 the middle number is the breaking one. Once is enough until the next
   version is published.
2. Add a section and, for a new middle number, a row to
   [crates/CHANGELOG.md](crates/CHANGELOG.md), and set the same Irori requirement and crate
   version in `fixtures/outside-extension/`. Set the crate version in
   `templates/extension/Cargo.toml` as well: its CI job fails until the two agree.
3. Run `cargo check` in the workspace, `crates/irori-ui`, `crates/irori-ui-kit`,
   `extensions/automations/app` and `demo/rules`, so each `Cargo.lock` has the new version.

The check compares Rust code only. It does not see a change to what is sent between Irori and an
extension, such as a renamed JSON field; the fixtures and
[docs/specs/protocols.md](docs/specs/protocols.md) cover that. It also does not see that an addition
needs a newer Irori than the changelog's row says. That raises the middle number too.

### Publishing the crates

The crates go to [crates.io](https://crates.io). Publishing can't be undone: a version there can be
withdrawn from new use, not replaced.

When Irori is released and the crates have a version crates.io doesn't, the release workflow checks
it and then waits. A reviewer approves it on the workflow run's page: **Review deployments** →
`crates-io` → **Approve and deploy**. Pre-releases of Irori never publish the crates.

- Approve before raising `crates/irori-types/next-release`: until crates.io has a new middle number,
  `check-crates` requires its changelog row to start at the release in that file.
- Afterwards, take "(not yet published)" out of the version's title in the changelog on `main`. From
  then on CI compares every change with that version.
- The run stays open while it waits, and GitHub can't run its other failed jobs again until it ends.
  A rejected publish marks the run as failed; the Irori release is not affected.
- If publishing fails partway, run the failed job again. It publishes only what is missing.

#### Setting it up (once)

crates.io accepts a crate's first version only from a person, so until this is done the workflow
skips the crates with a warning. Keep this order: a publisher registered before the environment has
reviewers could publish without approval.

1. Sign in to crates.io, confirm your email address, and make an
   [API token](https://crates.io/settings/tokens) that expires in a day, with the scope
   `publish-new`. Publish 0.1.0 from the release its changelog row starts at:

   ```sh
   git switch --detach v1.10.0
   cargo publish --locked -p irori-types -p irori-protocol --dry-run
   cargo login      # paste the token
   cargo publish --locked -p irori-types -p irori-protocol
   cargo logout
   ```

   Revoke the token on crates.io. Add a second owner to both crates, so one lost account doesn't
   lock them.
2. On GitHub, in the repository's Settings → Environments, make the environment `crates-io`:
   - **Required reviewers**: who may approve. Leave "Prevent self-review" off if the person who
     pushes the tag may also approve.
   - **Deployment branches and tags**: "Selected branches and tags", with one rule for the tag
     `v*`.
   - Turn off "Allow administrators to bypass configured protection rules".
3. On crates.io, for **each** of the two crates: Settings → Trusted Publishing → Add → GitHub, with
   owner `irori-org`, repository `irori_os`, workflow `release.yml` and environment `crates-io`.
   Then turn on "Require trusted publishing for all new versions".
4. Take "(not yet published)" out of the changelog, and only then raise `next-release`.

### Keep the checks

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
fixtures/      golden examples, valid and invalid, checked by the tests, and an extension built
               from outside the workspace
crates/        irori-types, irori-core, irori-protocol, irori-rules, irori-recorder,
               irori-config, irori-client, irori-cloud, irori-fmp4, irori-forecast, irori-flow-types,
               irori-flows, irori-ha-discovery, irori-helpers, irori-node-runtime, irori-ui-kit,
               irori (the binary), and irori-ui
               (the Leptos web UI: wasm, built by `cargo xtask ui`, outside the workspace)
extensions/    first-party extensions: automations, files, demo, and protocols/{airgradient, bambu,
               cast, cloudflared, echonet, ecoflow, esphome, eufy, forecast_solar, homeassistant,
               matter, met_no, mqtt, onvif, petkit, switchbot, tesla, tplink, tuya, zigbee}
templates/     templates/extension: a complete extension for authors elsewhere to copy, outside the
               workspace, with its own CI and release workflows
android/       the Android app: Irori's page full screen, at home and away (Kotlin, its own build)
demo/          the web UI with its server faked in the browser (`cargo xtask demo`)
return-page/   the page at my.irori-os.com that sends a person back to their Irori after a vendor's sign-in
extras/        irori-assist (providers and prompts; the control plane is in the default build, weights are not)
xtask/         repository automation (`cargo xtask …`)
```

## Listing an extension from another author

[extensions/community.toml](extensions/community.toml) lists extensions that are not official, for
the Extensions page to show. **The review is the protection:** Irori does not limit an extension to
the access it declares, so an extension can do anything Irori can.

Irori reads the list from `main`. A merged change is in use within a day, and a package is never
installed without checking the current list first.

A pull request adds or changes one entry and nothing else. The fields are in
[docs/specs/extensions.md](docs/specs/extensions.md) §3.1. To try the entry first, start Irori with
`IRORI_COMMUNITY_LIST=<your file>`. The reviewer checks that:

- the repository is public, holds the source of this version, and has the licence the entry says;
- the code of this version does what its description says, and nothing harmful, and the libraries it
  uses are known ones. A new version needs a new review, of what changed since the last one;
- the packages are on the releases page and are built from that source by a public build, and each
  SHA-256 and size is that package's;
- `permissions` is the whole `[permissions]` table of the manifest, with every field of it (`api`,
  `lan`, `bluetooth`, `network`, `serial`, `host_fs`, `host_shell`, `expose`), and the extension
  needs each one for what it does. `$CONFIG` in `host_fs` includes the saved passwords;
- `without_sign_in` has the `webhook` and the `public_file` of the manifest's
  `[[contributes.protocol]]`, if it has them, and the code checks the token of every webhook message;
- the id and the name are not those of an official extension or of a part of Irori, or easy to mistake
  for one;
- the person who opened the pull request is the author, or has the author's agreement.

A review can miss a bug or a harmful library, and the page tells people to install only extensions
whose author they trust. An entry whose extension turns out to be harmful, or is no longer available,
is removed. That stops new installs. It does not uninstall the extension from a home that has it.

## AI-assisted work

AI-assisted contributions are welcome. You remain the author and bear the responsibility of the change. Large amounts of
generated code that nobody has checked will be closed. The rules above apply the same way:
an assistant doesn't get to skip or weaken a test either.

If AI wrote a meaningful part of the change, say so in the pull request description, along with
what you checked and what you couldn't. For example: "Written with help from AI; checked with the
workspace tests and on a Raspberry Pi." You can add how you used it. Using AI only for research,
proofreading or checking your own code doesn't need a mention.

Naming the AI tool (such as Codex or Claude Code) or the model is optional. Do say where you tested
when it matters, such as the operating system, browser or device model. Leave out private prompts,
session links and personal details, including anything that identifies your home.

## License

Contributions are accepted under the project's license, Apache-2.0 ([LICENSE](LICENSE)).
