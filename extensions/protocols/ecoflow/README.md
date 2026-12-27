# irori-protocol-ecoflow

EcoFlow River 3 and River 3 Plus power stations over Bluetooth: battery level, input and output
power, charge limits, and the AC output. EcoFlow's servers are used once, to sign in, and not after
that. A home that uses the power stations as UPSes can charge them when power is cheap, and read
what they feed.

EcoFlow publishes no Bluetooth API. The protocol was worked out by the authors of
[`ha-ef-ble`](https://github.com/rabits/ha-ef-ble) and
[`ef-ble-reverse`](https://github.com/rabits/ef-ble-reverse) (both Apache-2.0). No code is taken
from them; the packet layout, the login steps and the field numbers are. EcoFlow can change any of
it with a firmware update.

Logging in needs a table of 65,280 bytes that every known power station shares
(`src/login_key.bin`). It comes from EcoFlow's app and was published by `ef-ble-reverse`. It is
EcoFlow's data, included so that Irori can work with power stations people own; Irori's licence
does not cover it.

## Before you connect

- **A power station accepts one Bluetooth connection at a time.** While Irori is connected, the
  EcoFlow app and Home Assistant cannot use Bluetooth with it. The app still reaches it through the
  EcoFlow cloud if the power station is on Wi-Fi. Irori connects only to the power stations you
  add. One it finds is shown under **+ Add device** and left alone until then, and removing one
  from Irori disconnects it.
- **The power station must be bound to your EcoFlow account**, in the EcoFlow app.
- **The login does not prove that a power station is genuine.** A device nearby that pretends to be
  yours, with its serial number, receives a digest of your user ID and that number, from which the
  user ID can be worked out. With it, someone in Bluetooth range can log in to your power station.
  This is how EcoFlow's protocol works; Irori cannot prevent it.

## Setup

1. **Bluetooth.** Use this machine's Bluetooth adapter, or an ESPHome Bluetooth proxy listed in
   the settings of the ESPHome extension (0.9.0 or later). The proxy must allow connections:
   `active: true` under `bluetooth_proxy:`, which is ESPHome's default.
2. **Sign in.** On the Extensions page, press **Sign in** on EcoFlow and enter the email address and
   password of your EcoFlow account. Irori sends them once to `api.ecoflow.com`, which answers with
   the number of your account (its user ID). Irori keeps only that number: a power station checks it
   at each connection.
3. **Add.** Power stations nearby are shown under **+ Add device**. Add yours, and Irori connects
   usually within a few seconds.

An account that signs in with Apple or Google has no password, and one with a phone number in
mainland China uses other servers. For those, enter the user ID under **Manual
setup** in the settings instead. The setup form of `ha-ef-ble` in Home Assistant shows it.

The settings, all optional:

```toml
[ecoflow]
# This machine's adapter, and ESPHome's proxies. Both are on by default.
bluetooth = true
bluetooth_proxies = true
# Only without a sign-in. A secret: kept in secrets.toml and never shown again.
user_id = "…"
```

## What it shows

| Entity | What |
|---|---|
| Battery | Battery level, in % |
| Input power, Output power | All inputs and all outputs together, in W |
| AC input power, AC output power, Solar input power | In W |
| Plugged in | Whether it has mains power |
| AC output | A switch: the AC sockets |
| Charge limit | 50 to 100 %: charging stops here |
| Discharge limit | 0 to 30 %: discharging stops here |
| AC charging power | From 50 W to the maximum the power station reports |

Power is rounded to whole watts. An automation changes these with `switch.turn_on`,
`switch.turn_off` and `number.set_value`.

## How it works

- **It stays connected**, and the power station sends what changes. After a lost connection it
  tries again after 5 seconds, then less and less often, up to every 5 minutes. With more than one
  way to reach a power station, it starts with the one that hears it best and then tries the
  others in turn.
- **A command is sent once and never repeated.** One that waits more than 5 seconds for earlier
  commands is not sent. It succeeds when the power station reports the new value. Without that
  report within 8 seconds it fails, and the change may still have been made: the entity shows what
  the power station says. If sending it takes that long, Irori also closes the connection, so that
  the command does not arrive later, and connects again.
- **A refused login is not tried again** when the account is the wrong one, or when the power station
  is bound to another account or to none. After correcting it, sign in again.
- **It answers when the power station asks for the time**, with the time zone of the home. A power
  station that does not get an answer does not send its settings.
- **The connection is closed when the extension stops**, so other apps can use it.
  On Linux, a connection can outlive an extension that was killed. When it starts, it therefore
  closes any connection this machine still has to a power station you added, also one of
  another program.

## Not yet

- **Tried on every model, and in every way.** Signing in, the readings and the discharge limit were
  tried on a real River 3 Plus, through a Mac's own Bluetooth adapter. Not tried on real hardware:
  a River 3, an ESPHome Bluetooth proxy, the AC output, the charge limit and the AC charging power.
  Those were tried only on the stand-in below.
- The 12 V and USB outputs, energy totals, backup reserve, temperatures, the extra battery and the
  light of a River 3 Plus.
- Other EcoFlow models.

## Tests

`src/fake.rs` is a stand-in for the ESPHome extension with a River 3 behind it. `dev/lab/esphome`
has a River 3 near one of its Bluetooth proxies, to run the whole path between the real processes.
