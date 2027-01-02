<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/irori-banner-a-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/irori-banner-a.svg">
    <img src="assets/irori-banner-a.svg" alt="IroriOS: a fast, modular, single-binary smart home core written in Rust" width="640">
  </picture>
</h1>

<p align="center">
  <a href="https://try.irori-os.com"><img src="assets/try-irori.svg" alt="Try Irori in your browser" width="300"></a>
</p>

<p align="center">
  Explore a simulated home: switch its devices, change and run its automations, open its
  dashboard, ask its assistant.
  <br>
  Nothing to install and no account.
</p>

<p align="center">
  <a href="INSPIRATION.md"><b>Why and what</b></a> ·
  <a href="ROADMAP.md"><b>How and when</b></a> ·
  <a href="docs/guide.md"><b>Guide</b></a> ·
  <a href="docs/specs/entities.md"><b>Entity model</b></a> ·
  <a href="docs/specs/extensions.md"><b>Extensions</b></a> ·
  <a href="dev/README.md"><b>Try it on a Mac</b></a>
</p>

> An irori is the sunken hearth at the center of a traditional Japanese home: one small fire the
> whole household gathers around.

https://github.com/user-attachments/assets/f9a4ef87-224c-478a-bbd5-c34d26fa0f64

<p align="center"><sub>A 109-second tour: a floorplan drawn from a picture, automations with their
run traces and backtests, a dashboard written by the assistant, and the network
map.</sub></p>

## What it does today

- **Devices:** everything in the home on one page, live, and switchable. Extensions bring the
  devices; ESPHome devices on your network are found automatically.
- **Floorplan:** the home drawn with its walls, doors and windows, and the devices live on it.
- **Automations:** flows drawn on a canvas. Every run is traced, near-misses are kept, and a flow
  can be dry-run or tested against the last 24 hours ([flows](docs/specs/flows.md)).
- **People and rooms:** a person who is given only some rooms cannot see or use the rest of
  the home. An owner-only log records every change and every refusal
  ([access](docs/specs/access.md)).
- **API and command line:** programs use scoped tokens ([API](docs/specs/api.md)), and the same
  binary controls a running Irori ([CLI](docs/specs/cli.md)).

<p align="center"><img src="https://github.com/user-attachments/assets/7001ddf2-9ee8-4672-8972-c1d264aa8928" alt="The network map: 20 devices on Zigbee, Matter and ESPHome, with messages moving between them and Irori" width="720"></p>

<p align="center"><sub>The network map of a home with 20 devices: Zigbee, Matter over Thread and
Wi-Fi, and ESPHome. Each moving light is a message between two devices, or from a device to
Irori.</sub></p>

<p align="center"><img src="https://github.com/user-attachments/assets/30dafac1-1406-4ca0-94f0-cfb29676c168" alt="The Extensions page: 13 protocol extensions, the Demo extension and Automations" width="600"></p>

<p align="center"><sub>The Extensions page: 13 protocols, the Demo extension and Automations. Each
one installs separately; none is compiled into the core.</sub></p>

## Install

```sh
curl -fsSL https://github.com/irori-org/irori_os/releases/latest/download/install.sh | bash
```

This checks the download against the [release](https://github.com/irori-org/irori_os/releases)'s
`SHA256SUMS` and installs `irori` in `~/.irori/bin`. Open a new shell to pick it up. Linux and
macOS, x64 and arm64. Other ways to install are in
[the guide](docs/guide.md#installer-options).

Already running Home Assistant? Irori can
[run beside it](docs/beside-home-assistant.md) on the same machine.

To open Irori when you are away from home, see [Open Irori from the internet](docs/remote-access.md).

## First run

```sh
irori run                                  # http://127.0.0.1:8480
```

Open the page. It asks for the setup code Irori printed as it started (also in `setup.code` in
its data directory, or `journalctl -u irori` under systemd), then who you are and a password.
From then on Irori asks who is there before it shows anything.

Until that owner exists, Irori listens only on `127.0.0.1`. To set it up from another device,
such as your phone:

```sh
irori run --bind 0.0.0.0:8480 --allow-unauthenticated-lan --tls
```

`--allow-unauthenticated-lan` says you accept that the home is open to whoever has the code
until the owner is set up. `--tls` answers https only, so the password travels encrypted: Irori makes
its own certificate the first time (your browser asks about it once), or uses `tls/cert.pem`
and `tls/key.pem` from the data directory.

## Learn more

- [The guide](docs/guide.md): running Irori, adding devices, rooms, helpers and the config files.
- [CONTRIBUTING.md](CONTRIBUTING.md): building from source, the checks, and how changes are
  reviewed. [dev/README.md](dev/README.md) runs Irori, or a pull request, in a Raspberry Pi-like
  container.
- [SECURITY.md](SECURITY.md): reporting a vulnerability.

## Maintainers

[@nicosandller](https://github.com/nicosandller) and
[@superflyer11](https://github.com/superflyer11) review and merge pull requests, triage issues
and set milestones.

## License

Apache-2.0. See [LICENSE](LICENSE).
