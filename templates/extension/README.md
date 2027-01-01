# Irori extension template

A small, complete extension for [Irori](https://github.com/irori-org/irori_os), to copy and turn
into your own. It reads AirGradient air monitors on the local network: carbon dioxide, PM2.5,
temperature and humidity as sensors, and one of the monitor's settings as a switch. It has tests,
CI and releases, and needs only the published crates `irori-types` and `irori-protocol`, not a
checkout of Irori.

Irori has an official AirGradient extension that does more. Use that one in your home.

## Try it

You need stable [Rust](https://rustup.rs), an Irori 1.9 or later, and `python3` and `curl` for
the installation test. No device is needed: a made-up monitor is included.

```sh
scripts/cargo.sh test            # the extension against the made-up monitor
scripts/package.sh               # dist/irori-ext-air-monitor-<target>.tar.gz
scripts/smoke.sh "$(command -v irori)" dist/*.tar.gz
```

`smoke.sh` starts a new, temporary Irori, installs the package by its address, and checks that the
extension runs and finds its device. It does not touch your own Irori.

To see it on Irori's page, run the made-up monitor and offer the package on this computer. Each
command keeps running, so use two terminals:

```sh
cargo run --example fake_monitor -- 8081
python3 -m http.server 8082 --bind 127.0.0.1 --directory dist
```

Then:

1. Install the package by its address:
   `irori extensions install-url http://127.0.0.1:8082/<name of the package>`. This command needs
   Irori 1.10: it fails in older versions.
2. Add `127.0.0.1:8081` to `monitors` in the extension's settings.
3. Add the monitor from the devices Irori has found.

## What is where

| File | Contents |
|---|---|
| `irori-extension.toml` | The manifest: name, version, what the extension brings, and its permissions |
| `config.schema.json` | The settings form. Generated from `src/settings.rs` |
| `src/lib.rs` | When to read, what to report, and how to answer a command |
| `src/monitor.rs` | The device's own API |
| `src/map.rs` | A reading as an Irori device, its entities and their states |
| `src/settings.rs` | What a person can set |
| `src/fake.rs`, `examples/` | The made-up monitor |
| `src/tests.rs` | The tests |
| `scripts/` | Build, package and installation test. CI and releases use them too |

## Make it your own

Copy this repository (on GitHub, **Use this template**), then:

1. **Choose an id**, in lowercase letters, digits and `_`, such as `acme_thermostat`. It is
   permanent: devices and settings are kept by it. Do not use the id of an official extension.
2. **Choose a program name**, such as `irori-ext-acme-thermostat`.
3. In `Cargo.toml`, set `name` to the program name, and set `description`. Choose a
   licence for your extension: replace the text in `LICENSE` and set `license` to match (see
   [Licence](#licence)).
4. In `irori-extension.toml`, set `id`, `name`, `description`, the program name in `run`, the
   `entity_kinds` you bring, and `iot_class`. Set `[permissions]` to what your program needs and
   no more: a device on the internet needs `network = ["api.example.com"]` in place of `lan`.
5. In `src/main.rs` and `examples/fake_monitor.rs`, change `irori_ext_air_monitor` to your program
   name, with `_` for each `-`. Delete the `dist` folder, which holds the old package.
6. Replace `icon.svg` with a square picture of your own.
7. Rewrite the code: `src/settings.rs` for what a person can set, `src/monitor.rs` for your
   device, `src/fake.rs` to answer as it does, and `src/map.rs` for its entities. `src/lib.rs` can
   stay much as it is for a device that is polled. Change `src/tests.rs` to match.
8. When that compiles, generate the settings form: `UPDATE_SCHEMA=1 scripts/cargo.sh test`. Do this
   after each change to `src/settings.rs`.
9. In `scripts/smoke.sh`, change the settings it writes and the serial number it looks for.
10. Replace this README.

Run the three commands under [Try it](#try-it) after step 6, and again after step 9.

Three rules keep a home working:

- Build a `unique_id` from something the device reports for itself, such as its serial number, and
  never change how it is built. Names, rooms and history are kept by it.
- Report what the device says, not what it was asked to do. A value it did not give is unknown,
  not zero.
- Answer every command within ten seconds, and return from `run` within five seconds of being told
  to stop.

The full contract is in Irori's specifications:
[the manifest](https://github.com/irori-org/irori_os/blob/main/docs/specs/extensions.md),
[protocols](https://github.com/irori-org/irori_os/blob/main/docs/specs/protocols.md) and
[entities](https://github.com/irori-org/irori_os/blob/main/docs/specs/entities.md).

## Release it

1. Set the same `version` in `Cargo.toml` and `irori-extension.toml`, build once, and commit
   `Cargo.lock` with them.
2. Push a tag with that version, such as `v0.1.0`.

The release workflow builds and publishes one package for each kind of computer. A person installs
the one for theirs with `irori extensions install-url` (Irori 1.10 or later) and its address:

```
https://github.com/<you>/<repository>/releases/download/v0.1.0/<program>-<target>.tar.gz
```

| Irori runs on | `<target>` |
|---|---|
| A Raspberry Pi, or other Linux on ARM | `aarch64-unknown-linux-musl` |
| Linux on Intel or AMD | `x86_64-unknown-linux-musl` |
| A Mac with an Apple chip | `aarch64-apple-darwin` |
| A Mac with an Intel chip | `x86_64-apple-darwin` |

Packages are not signed, and Irori does not yet enforce the permissions in the manifest. Tell this
to the people you give the address to.

## Stay compatible with Irori

CI installs the extension into Irori's latest release and into its main branch, on each change and
once a day. GitHub turns the daily run off in a public repository that has had no activity for 60
days; turn it on again on the repository's **Actions** page. When only the main branch fails, a change that is not released yet affects the
extension. To see it on your computer, build against a checkout of Irori:

```sh
IRORI_SOURCE=../irori_os scripts/cargo.sh test
```

`irori = ">=…"` in the manifest is the oldest Irori the extension works with. The
[changelog of the crates](https://github.com/irori-org/irori_os/blob/main/crates/CHANGELOG.md)
gives the Irori release each crate version was made with, which is the safe value. This template
names an older one, because it uses nothing newer and is tested with it. Raise the value when you
use an entity kind, a field or a manifest line that a later Irori added.

## Licence

This template is under the [BSD Zero Clause License](LICENSE) (0BSD): copy it, change it and
publish it under any licence, with no notice to keep. This covers only the template. The program
you build also contains `irori-protocol`, `irori-types` (both Apache-2.0) and other libraries.
When you share it, follow their licences: put the licence texts that they ask for in a file named
`THIRD-PARTY-LICENSES` beside `LICENSE`. `scripts/package.sh` and the release workflow include that
file in the package when it exists. A tool such as
[cargo-about](https://github.com/EmbarkStudios/cargo-about) can collect the texts.
