# irori-protocol-airgradient

AirGradient air monitors, read on the local network over the HTTP API each monitor serves itself,
with four of their settings: the LED bar's mode and brightness, the display's brightness, and
whether readings are posted to AirGradient. Nothing talks to AirGradient's cloud.

It is written from AirGradient's published description of the local API (`docs/local-server.md`
in its firmware repository, for firmware 3.0.10 onwards) and tested against a fake monitor in the
test code. The shape of a real monitor's `GET /config` answer (firmware 3.7.1) was checked
against it, and monitors on a real network were found over mDNS and read with nothing listed.
**No change has been sent to a real monitor yet.**

## What it does

- **Finds monitors on the local network** by the mDNS announcement each one makes
  (`_airgradient._tcp`), and **reads each one found, and each monitor in `known_hosts`**, with
  `GET /measures/current` every `poll_seconds` (60 by default), reporting what changed.
- **A monitor is one device**, identified by the serial number it reports, so it survives a new
  address. Two known hosts that turn out to be the same monitor are one device, and so is a
  monitor that is both listed and found.
- **A reading becomes a sensor the first time the monitor gives it.** One the monitor leaves out
  or sends as `null` is absent, never zero: a model without that sensor never shows it, and a
  reading that goes missing later is unknown until it is back.
- **A monitor that misses two readings** is marked unavailable and shown in the extension's
  health. It is asked again, less often, up to every five minutes (or every poll, if that is
  longer), and comes back on its next reading.
- **Everything a monitor sends is bounded:** ten seconds for a whole exchange, 64 KB for an
  answer, 32 monitors read (known hosts first, then those found), and 32 serial numbers in one
  run. An answer that isn't status 200 with a JSON object carrying a serial number is not a
  reading. A redirect is never followed.

## Finding monitors

- **An announcement is anyone's word**, so it is only trusted for where to ask. Its addresses
  get the same check as a known host's: only a local address is ever asked, and always on port
  80, whatever port was announced. Its name and the serial number it claims are length-checked.
  The monitor is identified by the serial number in its own readings, as a listed one is.
- **A monitor found that `known_hosts` already reads** is left to its known host while it answers
  there. If it stops answering there and is announced elsewhere, it is read at the announced
  address, as the same device.
- **A monitor that moves** (announced again at a new address) is asked there from its next
  reading on, as the same device with the same entities.
- **A monitor that stops announcing** is still read. Nothing is removed for a missed
  announcement: like a listed monitor, it goes unavailable when it stops answering, and comes
  back with its entities and history when it answers again.
- Monitors found are kept for the run; after a restart they are found again.
- With no monitor listed and none found yet, the extension is healthy: it is waiting.

## A monitor's settings

Each reading, a monitor is also asked for its settings (`GET /config`). Four of them are shown on
its device, under Settings, and can be changed:

| Field | Shown as | Values |
|---|---|---|
| `ledBarMode` | LED bar mode: a select | `co2`, `pm`, `iaqs`, `off` |
| `ledBarBrightness` | LED bar brightness: a number | 0 to 100 % |
| `displayBrightness` | Display brightness: a number | 0 to 100 % |
| `postDataToAirGradient` | Post data to AirGradient: a switch | on, off |

- **Only an indoor model** (a model code starting `I-`) is shown with the LED bar and display
  settings. Posting to AirGradient is shown for every model.
- **A change is one field with a documented value**, sent with `PUT /config`. A value that isn't
  documented is refused here and never sent. Calibration, tests and every other field are never
  sent.
- **What is shown is what the monitor gives back.** After a change the settings are read again,
  and that answer is shown, never the value asked for.
- **A monitor that takes its settings only from AirGradient's cloud** (`configurationControl`
  is `cloud`) is sent nothing: the change fails and says so. Allow local changes in AirGradient's
  dashboard first.
- **A refusal fails the change** with the monitor's own words. A monitor that can't be reached, or
  doesn't answer within eight seconds, makes the change unavailable, and it isn't sent again: the
  next reading of its settings shows whether it took it.
- A monitor that gives no settings (one that answers `/config` with an error, say) is read as
  before, with no settings shown.

## Readings

| Field in the monitor's answer | Sensor | Unit |
|---|---|---|
| `rco2` | Carbon dioxide | ppm |
| `pm01`, `pm02`, `pm10` | PM1, PM2.5, PM10 | µg/m³ |
| `pm02Compensated` | PM2.5, corrected | µg/m³ |
| `pm003Count` | PM0.3 count | particles/dL |
| `atmp`, `atmpCompensated` | Temperature; Temperature, corrected | °C |
| `rhum`, `rhumCompensated` | Humidity; Humidity, corrected | % |
| `tvocIndex`, `noxIndex` | VOC index, NOx index | none: Sensirion's indexes, not concentrations |
| `wifi` | Signal strength (diagnostic) | dBm |

The monitor's own value and its corrected one are both shown, as the monitor gives them; on an
indoor monitor the corrected temperature and humidity repeat the uncorrected ones.

AirGradient's description gives no unit for `rhum` and `wifi`; percent and dBm are taken from
its example values.

## Settings

```toml
# extensions/airgradient.toml
find_monitors = true   # on when left out
known_hosts = ["10.0.30.21", "airgradient_0a1b2c3d4e5f.local"]   # for monitors mDNS can't reach
poll_seconds = 60   # 10 to 3600
```

If this machine can't listen for mDNS, the known hosts are still read; with none listed, the
extension fails and says why.

A known host is a private, loopback, or link-local IPv4 address, or a name under `.local`,
`.home.arpa`, `.internal`, `.lan`, or `.home`. A port, an IPv6 address, a public address, or an
internet name is refused, and no refusal repeats the value. A name is looked up again at every
reading, and only an address on the local network is ever asked.

A monitor names itself `airgradient_<serial number>.local`. Whether that name can be used here
depends on this machine resolving `.local` names, which hasn't been tried and which Irori's
static builds may not do; the monitor's address always works.

## Left out

- **The other settings:** the temperature unit, the particulate standard, calibration and tests,
  corrections, MQTT and the rest are neither shown nor sent.
- **Fields left unread:** `tvocRaw` and `noxRaw` (no unit given), the `…Standard` particulate
  values and the particle counts other than 0.3 µm, `boot`, `bootCount` and `ledMode`.
- **Older firmware** than 3.0.10, which has no local API.
