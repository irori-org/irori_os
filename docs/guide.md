# Guide

How to run Irori and use its web page, once it is installed. Install and the first run are in
the [README](../README.md#install).

## Installer options

Options go after `bash -s --`:

```sh
url=https://github.com/irori-org/irori_os/releases/latest/download/install.sh
curl -fsSL "$url" | bash -s -- --version 0.2.0    # a specific release
curl -fsSL "$url" | bash -s -- --system           # /usr/local/bin (needs root)
curl -fsSL "$url" | bash -s -- --binary ./target/release/irori   # a local build
```

`releases/latest` skips pre-releases (tags with a `-`, such as `0.3.0-beta.1`); install those
with `--version`. For a `--system` install, [install/irori.service](../install/irori.service) is a
systemd unit that runs Irori as an unprivileged `irori` user with its data in `/var/lib/irori`.
`irori uninstall` removes what the installer put down, and leaves a development binary where it
is.

## Updating

```sh
irori update
```

Run it on the machine that Irori runs on, in the folder that you started it from. It looks for a
new version, asks before it changes anything, makes a backup, installs the version and restarts
Irori. `irori update --check` only looks. When your home has an owner, sign in first with
`irori login`. The **Devices** page offers the same update.

Extensions update separately, on the **Devices** page or with
`irori extensions install <id> --update`. Update Irori first.

## Running it

```sh
irori run --log-level debug                # log every device and state change
irori run --config ~/.config/irori         # rooms, names, keys and irori.toml (default ./config)
irori run --data /var/lib/irori            # where the database lives (default ./data)
irori run --bind 0.0.0.0:8480 --allow-unauthenticated-lan
irori version                              # irori 0.7.0-dev (359d176), built 2026-09-16 07:30 UTC
irori version --json                       # the same, as JSON
irori help run                             # every option, its environment variable and default
```

`run` and `serve` are the same command. Every option is also an environment variable
(`IRORI_DATA`, `IRORI_CONFIG`, `IRORI_BIND`, `IRORI_BIND_FALLBACK`, `IRORI_TLS`,
`IRORI_LOG_LEVEL`, `IRORI_ALLOW_UNAUTHENTICATED_LAN`), and most can also go in `irori.toml` in
the config directory
([config §3.5](specs/config.md)). A flag wins over the file:

```toml
[server]
bind = "127.0.0.1:8480"
bind_fallback = "127.0.0.1:8481"   # optional; only used when bind is taken
log_level = "info"

[extensions]
disabled = ["demo"]          # applies while Irori runs; [server] needs a restart
```

If the port is taken, Irori uses `--bind-fallback` (`bind_fallback`) when one is set. With none
set, it takes the next free port above the taken one. Either way it logs where it ended up. A
deployment with a fixed, health-checked port (such as a container) should set
`IRORI_BIND_FALLBACK` equal to `IRORI_BIND`, so a taken port fails loudly instead.

**Command line.** The same binary talks to a running Irori. `irori status` is the quick check,
`irori login` keeps a session the way the page does, and `irori --help` lists the rest (devices,
entities, extensions, `token`, automations and more). `--json` prints one JSON document. See
[docs/specs/cli.md](specs/cli.md).

**HTTP API.** Until the owner is set up, a home answers whoever has the setup code it printed as
it started (also in `data/setup.code`). Once the home has a password, send a token made in
Settings → Programs:

```sh
curl -s -H "x-irori-setup-code: $(cat data/setup.code)" http://127.0.0.1:8480/api/home
curl -s -H "Authorization: Bearer irori_…" http://127.0.0.1:8480/api/states
```

## On a phone

Open Irori's address in the phone's browser. To keep it on the home screen, where it opens with
its own icon:

- **Android (Chrome):** the ⋮ menu, then **Add to Home screen**, then **Install**.
- **iPhone (Safari):** the Share button, then **Add to Home Screen**.

The icon opens the Devices list.

An iPhone opens it full screen. Android opens it full screen only over https with a certificate
the phone trusts. The one Irori makes itself is not trusted by a phone, so there
Android saves a shortcut that opens in the browser.

A dashboard's own full-screen page (`?kiosk`) can be added too: the shortcut opens that
dashboard.

**The Irori app for Android** uses the home address at home and the outside address elsewhere. It
is a test build for now ([how to install it](../android/README.md)). One address is enough.
At home, the app connects over https to the same port the browser uses, and knows Irori by its
certificate, so there is nothing to turn on. Irori must listen on the home network (`--bind
0.0.0.0:8480 --allow-unauthenticated-lan`). To connect the app, open **Settings → Phone app** on
another screen. It fills in the addresses Irori knows, and **Show QR code** is available once there
is at least one. Scan the code with the app. It also signs you in, so do not share the code: it
works once, for five minutes.

## Devices, rooms and extensions

The web page has Floorplan, Devices, Extensions and Settings pages, plus the assistant once a
model is set; `/` opens Settings. Dashboards you can open are listed above these in the sidebar,
and extensions with a page of their own, such as Automations, below them. No extension is built
into the binary: install the ones you want on the **Extensions** page.

**Adding devices.** Nothing joins the home on its own. Open **+ Add device**, pick the extension,
and it lists what it has found and what each device would bring, with **Add** on each or
**Add all**. Removing a device deletes everything Irori keeps about it (name, room, entities,
floorplan spot, history) and puts it back in that list. Uninstalling an extension removes its
devices the same way, and the passwords and keys you gave it: enter them again if you reinstall it.

**From outside the home.** The Cloudflare Tunnel extension opens Irori from the internet, once an
owner has a password: [remote-access.md](remote-access.md) has the steps.

**ESPHome.** Once the ESPHome extension is installed there is nothing to configure: it listens
for ESPHome devices announcing themselves on the network and connects to each one. A device with
encryption (`api: encryption: key:` in its YAML) is listed with a field for its key; paste it and
the device connects. The key goes into `secrets.toml`, readable only by Irori, and is never shown
again. See [extensions/protocols/esphome/README.md](../extensions/protocols/esphome/README.md),
which also shows how to try both kinds of device without hardware.

**Names and rooms.** Every device has one id, one name and one description. The id comes from
the protocol and the hardware address (`esphome_00_11_22_33_44_55`) and never changes. The name
starts as the firmware's; once you rename it, yours is the only name. Make floors and rooms on
the Settings page, and name, describe, place or remove a device on its own page. A device that
reports a room of its own (ESPHome's `area:`) never creates that room, but making a room by that
name collects every device asking for it.

**What happened on a device.** The **Activity** card on a device's page lists its changes in the
last 24 hours, newest first. It says which person, program, flow or extension caused a change, if
Irori knows. Select a line to open that entity's history. Values that change often, such as
temperature and power, are hidden until you select **Show measurements**, except on a device that
only measures.

**Helpers** are switches Irori keeps itself, such as "guests are over". Make them on the Devices
page's **Helpers** tab; they keep their state through restarts.

**Config files.** Everything you set (rooms, device and entity names, extension settings, keys)
is kept in plain TOML files in the config directory, and the page writes the same files you
would. Never commit `secrets.toml`. The files can also be edited by hand, or in the browser with
the **Files** extension, which keeps earlier versions and never opens `secrets.toml`: Irori
applies changes within a few seconds. A file that does not parse is ignored, with the reason in the log, and
the last good version keeps running. [docs/specs/config.md](specs/config.md) describes each
file.
