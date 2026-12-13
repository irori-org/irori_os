<h1 align="center">
  <img src="assets/irori-banner-a.svg" alt="IroriOS: a fast, modular, single-binary smart home core written in Rust" width="640">
</h1>

<p align="center">
  <a href="INSPIRATION.md"><b>Why and what</b></a> ·
  <a href="ROADMAP.md"><b>How and when</b></a> ·
  <a href="docs/guide.md"><b>Guide</b></a> ·
  <a href="docs/specs/entities.md"><b>Entity model</b></a> ·
  <a href="docs/specs/extensions.md"><b>Extensions</b></a> ·
  <a href="dev/README.md"><b>Try it on a Mac</b></a>
</p>

https://github.com/user-attachments/assets/f5341386-8b1c-4a1f-be13-fae26bd660b2

<p align="center"><sub>A 90-second tour of the Demo extension's house, recorded live, with no hardware:
the floorplan, adding devices, history charts, an automation running with its trace and backtest,
the network map, extensions, the assistant, light theme, and the phone layout.</sub></p>

## What it does today

- **Devices:** a registry with live state, and a Devices page that shows everything and switches it.
  Devices come from extensions, such as ESPHome, which finds devices on your network and connects to
  them, sensors and all.
- **Floorplan:** a page that draws the home (walls, doors and windows) with the devices live on it.
- **Automations:** an extension you install. Flows are drawn on a canvas, every run is traced,
  near-misses are kept, and you get dry runs and a 24-hour backtest
  ([flows](docs/specs/flows.md)).
- **People and rooms:** the first run asks who you are, with a password that locks the home to
  you, and the home's time zone ([config §3.10](docs/specs/config.md)). Give a person only some
  rooms and the rest of the home doesn't exist for them, on every page and address. A regular user
  can write automations that stay inside their rooms, and an owner-only activity log records every
  change and every refusal ([access](docs/specs/access.md)).
- **API and command line:** other programs use scoped tokens, and the page hears changes over
  `/api/ws` ([API](docs/specs/api.md)). The same binary talks to a running Irori
  ([CLI](docs/specs/cli.md)).

## Install

```sh
curl -fsSL https://github.com/nicosandller/irori_os/releases/latest/download/install.sh | bash
```

The installer picks the [release](https://github.com/nicosandller/irori_os/releases) for your OS
and CPU, checks its SHA-256 against the release's `SHA256SUMS`, installs `irori` in
`~/.irori/bin` and adds that folder to your shell config. Open a new shell to pick it up.
Releases are built for `linux-x64` and `linux-arm64` (both static musl), `darwin-x64` and
`darwin-arm64`.

Installer options, a system-wide install and uninstalling are in
[the guide](docs/guide.md#installer-options).

Already running Home Assistant? [docs/beside-home-assistant.md](docs/beside-home-assistant.md)
installs Irori on the same machine, next to Home Assistant Container or Core, and connects the
two with no address to type.

## First run

```sh
irori run                                  # http://127.0.0.1:8480
```

Open the page. The welcome asks first for the setup code Irori prints as it starts (it also keeps
it in `setup.code` in its data directory; under systemd, `journalctl -u irori` shows it), then
who you are and for a password; from then on Irori asks who is there before it shows anything.
Until that owner is set up the home is open to whoever has the code, so Irori listens only on
`127.0.0.1`. To reach it from another device, such as your phone, pass both
`--bind 0.0.0.0:8480` and `--allow-unauthenticated-lan`: the first makes Irori listen beyond
this machine, and the second says you accept that while the home is open. Add `--tls` to serve
https so the password travels encrypted: Irori makes its own certificate the first time (your
browser asks about it once), or uses `tls/cert.pem` and `tls/key.pem` from the data directory.

## Using it

[The guide](docs/guide.md) covers running Irori (its options, `irori.toml`, ports, the command
line and the HTTP API) and the web page: adding devices, ESPHome, names and rooms, helpers and
the config files.

## Development

Building from source, the checks CI runs and the repository layout are in
[CONTRIBUTING.md](CONTRIBUTING.md). To try Irori, or a pull request, in a Raspberry Pi-like
container, see [dev/README.md](dev/README.md).

## Maintainers

- [@nicosandller](https://github.com/nicosandller)
- [@superflyer11](https://github.com/superflyer11)

Maintainers review and merge pull requests, triage issues and set milestones.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md): one change per pull request, the checks before
review, and how AI-assisted work is handled. Vulnerabilities go through [SECURITY.md](SECURITY.md).

## License

Apache-2.0. See [LICENSE](LICENSE).
