# irori-protocol-ecoflow

EcoFlow River 3 and River 3 Plus power stations over Bluetooth, without the EcoFlow cloud: battery
level, input and output power, charge limits, and the AC output. A home that uses them as UPSes can
charge them when power is cheap, and read what they feed.

EcoFlow publishes no Bluetooth API. The protocol was worked out by the authors of
[`ha-ef-ble`](https://github.com/rabits/ha-ef-ble) and
[`ef-ble-reverse`](https://github.com/rabits/ef-ble-reverse) (both Apache-2.0). No code is taken
from them; the packet layout, the login steps and the field numbers are. EcoFlow can change any of
it with a firmware update.

## Before you connect

- **A power station accepts one Bluetooth connection at a time.** While Irori is connected, the
  EcoFlow app and Home Assistant cannot use Bluetooth with it. The app still reaches it through the
  EcoFlow cloud if the power station is on Wi-Fi. Irori connects only to the serial numbers in its
  settings; one it finds and that is not listed is shown under **+ Add device**, and left alone.
- **The power station must be bound to your EcoFlow account**, in the EcoFlow app.

## Setup

1. **Bluetooth.** Use this machine's Bluetooth adapter, or an ESPHome Bluetooth proxy listed in
   the settings of the ESPHome extension (0.9.0 or later). The proxy must allow connections:
   `active: true` under `bluetooth_proxy:`, which is ESPHome's default.
2. **User ID.** The number of your EcoFlow account, not its email address. The setup form of
   `ha-ef-ble` in Home Assistant can look it up from your EcoFlow sign-in, and shows it.
3. **Key table.** Logging in needs a table of 65,280 bytes that comes from EcoFlow's app. Irori
   does not include it, because it is not Irori's to distribute. The script `util/login_key_gen.py`
   of `ef-ble-reverse` writes it to `login_key.bin`. Copy that file to the folder `ecoflow` in
   Irori's configuration directory:

   ```
   <configuration directory>/ecoflow/login_key.bin
   ```

   Irori looks for it every 30 seconds, so no restart is needed. The status of the extension shows
   the full path while the file is missing.
4. **Settings:**

   ```toml
   [ecoflow]
   # A secret: kept in secrets.toml and never shown again.
   user_id = "…"
   # The serial numbers of the power stations to connect to.
   stations = ["R651ZXXXXXXX0000"]
   # This machine's adapter, and ESPHome's proxies. Both are on by default.
   bluetooth = true
   bluetooth_proxies = true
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
- **A command is sent once and never repeated.** It succeeds when the power station reports the
  new value. Without that report within 8 seconds it fails, and the change may still have been
  made: the entity shows what the power station says.
- **A refused login is not tried again** when the user ID is wrong, or when the power station is
  bound to another account or to none. After correcting it, save the extension's settings to try
  again.
- **It answers when the power station asks for the time**, with the time zone of the home. A power
  station that does not get an answer does not send its settings.
- **The connection is closed when the extension stops**, so other apps can use it.

## Not yet

- **Tried on a real power station.** Everything here was built against a stand-in, from the public
  description of the protocol. The parts of the login are checked against published values, and the
  packet layout against a packet captured from a real power station; a complete login is not.
- The 12 V and USB outputs, energy totals, backup reserve, temperatures, the extra battery and the
  light of a River 3 Plus.
- Other EcoFlow models.

## Tests

`src/fake.rs` is a stand-in for the ESPHome extension with a River 3 behind it. `dev/lab/esphome`
has a River 3 near one of its Bluetooth proxies, to run the whole path between the real processes.
