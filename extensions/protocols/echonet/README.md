# irori-protocol-echonet

ECHONET Lite devices on the local network: the Japanese home-energy standard spoken by electric
water heaters (EcoCute), solar inverters, distribution-board meters and many other appliances.
Devices are found without an account and read over UDP port 3610. Nothing talks to a maker's
cloud.

**Not yet tried on a real device.** It is written from the ECHONET Lite specification and the
APPENDIX of device object definitions, with lessons taken from
[`hems_echonet_lite`](https://github.com/sayurin/hems_echonet_lite) and its `pyhems` library,
and tested against fake nodes in the test code.

## What it does

- **Finds devices** by sending ECHONET Lite's search (a Get of the node profile's instance
  list) to the multicast group `224.0.23.0` when it starts, again after 3 seconds, after 10, and
  five more times in the next four minutes, then every five minutes, and to each address in
  `known_hosts`. Each node found is kept, and is asked directly after a restart as well: a gateway
  can ignore the multicast search for some minutes after Irori restarts. A device that announces
  itself is found too.
- **Asks each device what it has** before reading anything: its identification number, its
  objects, and each object's property maps (what it answers, what it takes a Set for, what it
  announces). Only properties in an object's Get map are ever asked.
- **A device is one ECHONET object**, identified by its node's identification number and the
  object's code, so it survives a new address. One node with a water heater and a meter is two
  devices. A node is its IP address, asked on port 3610 whatever port it answers from. A second
  address that reports a known node's identification number is ignored while the first still
  responds; it takes over only once the first has stopped responding.
- **Reads every `poll_seconds`** (30 by default), one request at a time per node, and reports
  what changed. A value a device announces (`INF`, `INFC`) is taken at once; an `INFC` is
  acknowledged as the specification asks.
- **Learns how much a device answers at once.** A device that times out or answers every value
  empty is asked for half as many at a time, and the largest size it answered is kept. A
  device that answers only some of a request sets the size to what it answered.
- **Shows each object as soon as it answers.** Each is asked briefly first, and a question without
  an answer is sent once more after 4 seconds. An object that doesn't answer (a solar inverter at
  night, or a distribution board that hasn't given its energy unit) doesn't hold back the others:
  it is asked again at once with more time, then after 15 seconds and at longer intervals, up to
  every five minutes. The extension's health says how many have been found but haven't answered.
- **A node that doesn't say what it is** after three tries is set up again when it next answers a
  search.
- **A node that misses two readings** is marked unavailable and shown in the extension's health.
  While it does not respond it is asked every five minutes instead of every `poll_seconds`, and
  it comes back on its next answer or notification. A known host that has never answered is
  named in the health.
- **Never sends a Set by itself.** The only Set it ever sends is the one a user's command asks
  for, and only for a property in the object's Set map. It never reads the fault code (`0x88`),
  which slows some devices down.
- **Everything a device sends is bounded:** 1500 bytes a frame, 64 nodes (one per IP address),
  16 objects a node, 32 notifications held while a request waits, 32 known hosts. Only frames
  from a private, loopback or link-local IPv4 address are read. ECHONET Lite has no
  authentication: any host on the local network can send frames that look like a device's.

## Devices

### Electric water heater (`0x026B`)

A **water heater** entity whose modes are the heater's own heating modes (property `0xB0`):

| Mode | Value | Meaning |
|---|---|---|
| `auto` | `0x41` | The heater decides when to heat |
| `manual_heating` | `0x42` | Heat now |
| `manual_no_heating` | `0x43` | Don't heat |

Setting a mode sends `0xB0` alone. **Off** and **Target temperature** are offered only when the
heater takes a Set for its operation status (`0x80`) and its target (`0xB3`); many heaters, the
Mitsubishi SK376U among them, take neither. The current temperature is the tank's water
temperature (`0xC1`), the target is `0xB3`.

| Property | Sensor | Unit |
|---|---|---|
| `0xC1` | Water temperature | °C |
| `0xE1` | Hot water remaining | L |
| `0xE2` | Tank capacity (diagnostic) | L |
| `0xB2` | Heating | on/off |
| `0xC3` | Supplying hot water | on/off |
| `0x84`, `0x85` | Power, Energy | W, kWh |

Its settings and bath states, each a control when the heater lists the property in its Set map
and a read-only entity when it doesn't. Options keep the names Home Assistant's ECHONET Lite
integration gives them, except shift times, which read as times (Home Assistant's `at1300` is
`13:00`, `cleared` is `No shift`).

| Property | Entity | Control | Values |
|---|---|---|---|
| `0xB6` | Tank operation mode | select | `standard`, `saving`, `extra` |
| `0xC0` | Daytime reheating | switch | `0x41` on, `0x42` off |
| `0xC7` | Energy shift participation | switch | `0x01` on, `0x00` off |
| `0xC9` | Energy shifts per day | number | 1 to 2 |
| `0xCA` | Daytime heating shift time 1 | select | `No shift`, `9:00` … `17:00` |
| `0xD1` | Supplied water temperature | number | 0 to 100 °C |
| `0xD3` | Bath water temperature | number | 0 to 100 °C |
| `0xE3` | Automatic bath | switch | `0x41` on, `0x42` off |
| `0xE5` | Bath hot water addition | switch | `0x41` on, `0x42` off |
| `0xE6` | Bath lukewarm water | switch | `0x41` on, `0x42` off |
| `0xEA` | Bath | sensor | `running_hot_water`, `no_operation`, `keeping_temperature` |
| `0xEE` | Bath water volume | number | 0 to 65533 L |

On the SK376U, `0xB6`, `0xC0`, `0xC7`, `0xCA`, `0xD1`, `0xD3`, `0xE3` and `0xEE` are controls;
`0xC9`, `0xE5`, `0xE6` and `0xEA` are read-only. A command sets that one property alone.

A Mitsubishi heater's numbers take what its remote control offers, from Mitsubishi's EcoCute
owner's manual (the 2022 S, P, W, B, C and N series, the SK376U among them): supplied water
35 to 48 °C, 50 °C or 60 °C; bath water 35 to 48 °C; bath volume 100 to 400 L in steps of 20 L.
A number that takes only some values in its range, such as supplied water here, is a select
of those values (`35 °C` … `48 °C`, `50 °C`, `60 °C`); a value outside the list reads as
unknown. The same manual explains why hot water remaining can be more than the tank holds: the heater
counts hot water as the amount it makes once mixed with cold water at the tap.

### Solar power generation (`0x0279`)

| Property | Sensor | Unit |
|---|---|---|
| `0xE0` | Generating | W |
| `0xE1` | Energy generated | kWh |
| `0xE3` | Energy sold | kWh |

### Distribution board metering (`0x0287`)

| Property | Sensor | Unit |
|---|---|---|
| `0xC0` | Energy from the grid | kWh, in the board's own unit (`0xC2`) |
| `0xC1` | Energy to the grid | kWh, in the board's own unit (`0xC2`) |
| `0xC6` | Grid power (negative when selling) | W |
| `0xC7` | Current, R phase; Current, T phase | A |
| `0xC8` | Voltage, R to N; Voltage, N to T | V |

### Anything else

An object of another class becomes a device named "ECHONET Lite device" and its class code, when
it reports its own power (`0x84`) or energy (`0x85`); otherwise it isn't shown. The node profile
and controllers (`0x05FF`) are never shown.

A value the specification marks as "no data" (`0x7FFFFFFE`, `0xFD`, and the like) is unknown,
never zero.

## Settings

```toml
# extensions/echonet.toml
search = true                     # multicast search; off asks only known_hosts
known_hosts = ["192.168.1.40"]    # devices on another network (an IoT VLAN)
interface = "192.168.1.10"        # this machine's address to search from, when it has several
poll_seconds = 30                 # 10 to 3600
```

A known host or interface is a private, loopback or link-local IPv4 address. Everything is
optional: with no settings it searches the network the system picks.

Only one program on a machine can usually take ECHONET Lite's port in a useful way. Running this
extension on the same machine as Home Assistant's ECHONET Lite integration may leave one of them
without answers.

## Left out

- **The board's channels** (`0xB3`, `0xB7` and their ranges): reading them needs a Set of the
  channel range first, and this extension never sends a Set by itself.
- **Setting the clock** of a device, and every Set but the water heater's.
- **The water heater's fault status** (`0x88`), which is never asked; its installation location,
  remote control setting and clock (`0x81`, `0x93`, `0x97`); and its energy-shift forecasts
  (`0xC8`, `0xCB`, `0xCC`).
- **The generator meter** (`0x028E`) a solar unit carries beside it, unless it reports power or
  energy of its own.
- **Other classes' own properties**: air conditioners, batteries, EV chargers, lights and the
  rest are read only for their power and energy for now.
- **The Home Assistant extension** still shows only Home Assistant's own water heater modes, so
  an ECHONET heater bridged from Home Assistant doesn't show `manual_heating` and the like.
