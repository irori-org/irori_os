# Spec: the config directory

Status: **accepted for Phase 0** (M0.7). Changes go through a PR that updates this file, the
types in `crates/irori-types`, the loader in `crates/irori-config`, and the generated `schemas/`
together.

The CLI command tree that mirrors this (M1.7) is not in this spec; see ROADMAP §4.

---

## 1. Purpose

A protocol tells Irori what a device *is*. Only a person can say what it's *for*: that the
board called `sensor-fusion-radar` is the hallway one, and that the hallway is a room.

Those decisions have to live somewhere, or they vanish at the next restart. They live in a
directory of plain text files that a person can read, edit, diff, and keep in git — not in the
database. Authored intent is config; observed facts are data (ROADMAP D18).

```mermaid
flowchart LR
    device["the device<br/>(firmware)"] -->|name, suggested area| core
    config["the config dir<br/>(you)"] -->|name, room| core
    core["the core"] --> ui["UI · CLI · engines"]
    ui -->|"an edit writes the same files"| config
```

## 2. Where it is

`--config <dir>` (`IRORI_CONFIG`), default `./config`, alongside `--data` for runtime data. Irori
logs the absolute path at startup so there is never a question of which directory is in use.

A missing directory is not an error: Irori runs with nothing configured and creates the directory
on the first write. This is what a first run looks like, and a first run should not need a setup
step.

The page does have one. Until the home has an owner, the page opens on a welcome that asks who
you are, with a password, and then what time zone the home is in (§3.9, §3.10). The owner's
password is not optional: a home is reached from more than the room it is in, and the password
is what makes it somebody's. The time zone is filled in from the browser. Both are in Settings
afterwards.

What a first run doesn't need is anything before that: Irori starts, finds devices and serves its
API with nothing configured, which is what lets it be installed, scripted and checked before
anybody opens the page. It answers only to whoever has the setup code it printed as it started
(also in `<data>/setup.code`, `api.md` §1.1), which the welcome asks for first. That open state
ends the moment the owner is set up, and the code with it.

## 3. The files

```
config/
  irori.toml      settings for Irori itself: address, log level, extensions turned off
  areas.toml      the floors and rooms of the home
  floorplan.toml  the home as it is drawn: walls, doors, windows, where devices sit
  devices.toml    what you have said about a device
  entities.toml   what you have said about an entity
  secrets.toml    keys, passwords, tokens — one table per extension
  assistant.toml  which model answers, when one does (the key stays in secrets.toml)
  home.toml       where the home is, and its time zone
  backup.toml     when backups are made and where else they go (docs/specs/backup.md)
  users.toml      the people allowed in, and what each may do
  gone.toml       devices their extension said were gone, kept until they come back (§3.2)
  handovers.toml  devices handed over to another way of reaching them; only once there is one
  extensions/
    <id>.toml     an extension's settings that aren't secret
```

How the files relate to the core, the UI and the database:

![The files in the config directory and how they connect to the core, the UI, hand edits and the recorder database](img/config-dir.svg)

Every file is optional. A file that is absent means "nothing said".

### 3.1 `areas.toml`

A table per area, keyed by its id. The id is what other files refer to; the name is what people
see and may change freely.

```toml
[areas.hall]
name = "Hall"

[areas.kitchen]
name = "Kitchen"
floor = "ground"

[floors.ground]
name = "Ground floor"
level = 0

[floors.upstairs]
name = "Upstairs"
level = 1
```

A **floor** groups rooms. `level` is a whole number that orders floors, lowest first: 0 for the
entrance floor, 1 above it, -1 for a cellar. Two floors may share a level (a split-level house).
A room's `floor` is optional; a room without one is listed after the floors. A `floor` naming a
floor that isn't there is a warning, not a rejection (§6): removing a floor leaves its rooms where
they are, listed without a floor.

### 3.2 `devices.toml`

```toml
[devices.esphome_34_98_7a_2b_09_00]
name = "Hallway radar"
description = "Above the front door, facing the stairs"
area = "hall"          # a room's id, or `false` for "not in one"
```

Keyed by the device's id — the same id as its page's address and in the API (§4). Every field is
optional. `name` and `description` are the device's **only** name and description: nothing else
in Irori keeps a second one to fall out of step with (ROADMAP D36).

A device joins the home only when a person adds it. What an extension finds is a proposal, not a
decision: installing one never puts whatever is on the network into the home. Until it's added,
a found device is listed under **+ Add device**, on the screen for the extension that found it,
and nowhere else — it isn't on the Devices page, can't be switched, and nothing it reports is
kept. Its protocol goes on talking to it, and what it says is remembered, so adding it shows it
as it is now.

`added = true` records that a person added the device. Any other entry for the device (a name,
a room) is the same decision — that device is in the home. Earlier versions of Irori wrote
`added = true` for every device already in the home, so a home kept its devices across the change
to adding them by hand.

An entity without a device is in the home as soon as its extension describes it, because there is
no device to add. When the extension later gives such an entity a device, the device joins with
it: Irori writes `added = true` for it, and a spot the entity has on the floorplan becomes the
device's.

**Add all** on an extension's screen adds every device it has found at once, and **Add selected**
the ones ticked, in one edit of this file (`POST /api/devices/add`, [api.md](api.md) §3): the
same `added = true`, written once for the lot rather than once per device. It touches no other extension's devices.

**Removing** a device takes everything Irori keeps of it out of these files: its row here, its
entities' rows, and its spot on the floorplan. The device goes back to being found, listed under
**+ Add device**.

A device whose protocol keeps a network of its own is different (Zigbee, Matter;
[protocols.md](protocols.md) §5.1). Leaving it paired would leave it on the network, still
talking, and offered again as if it were new. So removing it unpairs it first. A Matter device
can belong to several apps at once; unpairing takes only Irori off it, and the others keep it.

- If the network lets it go, it is gone altogether. It has to be paired again to come back.
- If the device doesn't answer, nothing is removed and the page says why. A battery device is
  asleep most of the time, so this is common. The page then offers to remove it anyway, which
  drops it from the network's records without the device agreeing. That device may need a factory
  reset before it will pair again.
- Such a device can also be unpaired while it's only found, which is how to undo pairing the
  wrong thing.
- Removing from the home never becomes impossible. Removed anyway, a device leaves the home even
  when its network can't be asked at all (the extension stopped, the dongle unplugged); it is
  then found again if its protocol still knows it. The network's own controller has nothing to
  unpair, so removing it is only ever removing it from the home.

A device its protocol removes because a person unpaired it (above) is forgotten the same way.

A device its protocol removes **on its own**, with nobody asking, is not forgotten: it is
**gone** (issue #95). A network letting it go, the Home Assistant bridge no longer offering it,
the demo dropping a device it no longer has, a cloud account no longer listing it: none of these
is a person deciding, and on an MQTT broker any other client can publish the message that says
so ([protocols.md](protocols.md) §5, *Remove a device*). So:

- It leaves the home: it isn't listed, can't be switched, and nothing new is recorded for it.
- Its row here, its entities' rows in `entities.toml` and its spot on the floorplan are left as
  they are, and so is the history of its readings.
- `gone.toml` says when it went, what it was called and which entities it had, by id:

  ```toml
  [devices.zigbee_0x00158d0001a2b3c4]
  protocol = "zigbee"
  name = "Hall sensor"
  removed = "2026-12-01T10:00:00Z"

  [devices.zigbee_0x00158d0001a2b3c4.entities]
  "sensor.hall_sensor_temperature" = "0x00158d0001a2b3c4_temperature"   # entity id = the protocol's id
  ```

- Its entities' ids are held for it. Another entity asking for one meanwhile is given another
  (`_2`), so history kept for an id never joins a stranger's.
- If its protocol describes it again, it is in the home again at once, as it was: its name,
  room, floorplan spot, the same entity ids, and its history carrying on. Its table leaves
  `gone.toml`.
- The Devices page lists gone devices for the owner. **Forget now** (or `DELETE
  /api/devices/{id}`) forgets one for good, as Remove does: its rows in every file and its
  history.
- After **30 days** gone, it is forgotten for good the same way. Irori checks hourly.

`gone.toml` is a file of its own, written only once a device has gone, rather than a field in
this file: an older Irori refuses unknown fields here, and reads past an unknown file. Deleting a
table from it by hand forgets nothing: the device is no longer listed as gone or forgotten after
30 days, and its rows and history stay until it comes back and a person removes it. Forget now is
the way to forget one early.

An entity its protocol removes on its own (a device that lost a sensor, a bridge no longer
offering one) leaves the home the same way: its row in `entities.toml` and its history stay, and
its id is held for it until Irori restarts. If it is never back, its history is aged out by the
recorder's retention like any other (§3.5).

`ignored = true` is from when a device could be ignored rather than removed. A row that says it
still reads, so the rest of the file isn't refused, but that device is simply not in the home:
it's listed as found, to be added if wanted, and Irori drops the row the next time it writes the
file.

`area` has **three** states, not two, because "nobody has said" and "it isn't in a room" are
different answers:

| `area` | Means |
|---|---|
| absent | Nobody has said. The device's `suggested_area` may stand in (§5). |
| `"hall"` | That room. |
| `false` | Deliberately no room — the suggestion doesn't get to overrule it. |

Without the third state, telling Irori that a device suggesting "Study" is *not* in the study
would only clear the setting, let the suggestion back in, and put the device straight back. A
word like `"none"` would read better than `false`, but `none` is a perfectly good room id, so the
two have to be different types rather than different spellings. `area = true` is an error.

Removing a device — the "Remove" on its page — deletes everything Irori keeps of it: its row in
this file, its entities' rows in `entities.toml`, its spot on the floorplan, and the history of its
readings (ROADMAP D48). Nothing in Irori can refer to it afterwards, and once the files say nothing
about it, a restart can't bring it back. The device itself isn't told: it goes straight back to
being one its extension has found, listed under **+ Add device** at once — without waiting for it
to announce itself again — to be added back like any new device. `secrets.toml` is left alone:
which of an extension's secrets belongs to which device is the extension's business, and a key is
what an encrypted device needs to be added back.

Uninstalling an extension removes every device it brought in the same way, including ones that
aren't around at the time and ones kept as gone, so installing it again starts with nothing of it
in the home. (Asking whether to keep names and history through an uninstall is not built yet.)
Its table in `secrets.toml` goes too: a package installed under the same id later may come from
somebody else, and would be handed those secrets. Its `extensions/<id>.toml` and what it keeps under
`extension-data` stay.

### 3.3 `entities.toml`

```toml
[entities."esphome/34:98:7a:2b:09:00-binary_sensor-1594977085"]   # <protocol>/<unique_id>
name = "Hallway occupancy"
```

### 3.4 `secrets.toml`

One table per extension, holding that extension's secret settings. Settings that aren't secret go
in `extensions/<id>.toml` (§3.6), and the two are joined.

```toml
[esphome.keys]
"00:11:22:33:44:55" = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI="
```

An extension receives exactly its own table, checks it against its own config type, and is
restarted when that table changes ([protocols.md](protocols.md) §3). What's inside is the
extension's business: the ESPHome extension's shape is in its README.

Three tables are Irori's own and no extension's: `[assistant]` (§3.8), `[backup]`
([backup.md](backup.md)), and `[users]`, which holds the hash of each person's password under
`[users.passwords]` (§3.10). No extension is given them, and no extension can have one of those
ids ([extensions.md](extensions.md) §5).

Updating an extension keeps its table. Uninstalling removes it (§3.2).

The automations extension keeps the lock and alarm codes flows name under
`[automations.codes]`, a name and its code on each line ([flows.md](flows.md) §2.2.1).

Handled as a secret throughout:

- **Irori writes it readable by its own user only** (`0600`), setting the permission before
  writing a byte. A file a person created keeps their permissions until Irori next writes it.
- **Nothing quotes it.** A parse error names the line, never its contents (TOML's own messages
  would print the line). Settings types don't print their values in `Debug`. A value an
  extension rejects is described without being repeated.
- **The API writes it but never reads it back**, and writes only where an extension is asking
  ([protocols.md](protocols.md) §6.6).
- **Kept out of git.** The rest of the directory is meant to be committed; this file isn't. When
  Irori writes `secrets.toml` into a directory with no `.gitignore`, it adds one naming it, so
  `git add .` in the config directory can't pick it up by accident. An existing `.gitignore` is
  never touched.

### 3.5 `irori.toml`

Settings for Irori itself. The page may rewrite `[recorder]` and nothing else in this file.
`allow_unauthenticated_lan` lives in `[server]`, and a page that could set it would let anyone
who can reach Irori open it to the whole network. Rewriting `[recorder]` keeps every other
line, including comments.

```toml
[server]
bind = "0.0.0.0:8480"
bind_fallback = "127.0.0.1:8481"  # optional: where to listen if bind is already taken
allow_unauthenticated_lan = true
tls = true                    # serve over https; see below
terminal = "local"            # "local" (default), "any", or "off"; see below
log_level = "info"            # error, warn, info, debug, trace
data = "/var/lib/irori"       # relative paths are relative to this directory

[extensions]
disabled = ["demo"]

[recorder]
retain_days = 10          # detailed history, in days; at least 1
# summary_days = 365      # hourly summaries; leave out to keep them

[audit]
retain_days = 90          # the activity log, in days; at least 1
max_rows = 100000         # oldest rows go first; at least 1000

[updates]
check = true              # look for newer releases without being asked

```

A command-line flag, or its environment variable, wins over the file, and the file wins over the
default. `[server]` is read at startup; changing it while Irori runs logs that a restart is
needed. `[extensions] disabled` applies while Irori runs: naming an extension stops it, removing
it starts it again.

**Visitors from the internet.** A request with one of Cloudflare's headers (`cf-connecting-ip`,
`cf-ray`, `cf-visitor`) is from outside the home, whichever way `cloudflared` was started. Irori
refuses it with `403` while no owner has a password, sends it to https if it came over plain http,
marks its session cookie `Secure`, and does not treat it as local for the terminal. The visitor's
address in those headers counts for sign-in limits only while an extension with the `expose` permission
runs ([extensions.md](extensions.md) §7) and the request comes from this machine; otherwise anyone
could write a new one for each try. The headers only take trust away. To set this up, see
[remote-access.md](../remote-access.md).

`terminal` says from where an owner can open the terminal in the page: a shell that runs as
Irori's user account (`root` in the container images). `"local"`, the default, permits it only
from the Irori machine or over HTTPS, and never through Cloudflare. `"any"` also permits it from the
internet and over plain HTTP, where anyone on the network can read the keys that you type, including
your password. `"off"` removes it. A reverse proxy on the Irori machine, other than `cloudflared`,
makes every visitor look local. If you use one, set `"off"`. The terminal works on macOS and Linux only.

`[updates] check` is whether Irori looks for newer releases of itself and of its official
extensions, and for the current list of extensions from other authors, on its own: once after it
starts and twice a day, one request to GitHub for each, none of which says anything about the home. It is the only thing Irori asks the internet
without being told to. Left out, it is `true`. With `false`, the update on Irori's own device
still looks for all three when it is asked to (`update.check`), and installing or updating an official
extension still finds its newest release, and one from another author still reads the current list.
Read at startup.

`[recorder]` is how long entity history is kept. It applies while Irori runs: the History row
in Settings writes it, and an edit of the file is picked up within a couple of seconds.

- `retain_days` is the detailed history. Every change is kept that many days, and a sensor that
  measures or counts (`state_class` of `measurement`, `total`, or `total_increasing`) also gets
  a summary every five minutes, deleted on the same schedule. A day is 24 hours. Left out, it
  is 10. `0` is refused. The Devices page still draws the last day from these changes.
- `summary_days`, when set, is how many days of hourly summaries are kept. Those hours are
  rolled up from the five-minute rows. Leave the key out and the hourly summaries are kept.
  A set value is at least 1 and at least `retain_days`: the hours are not deleted while the
  changes they came from are still there. The week, month, and year on a sensor's history are
  drawn from these hours. A measurement is the average for the hour. A counter is how much it
  changed. A `total_increasing` sensor treats a drop as a reset.

`[audit]` is how long the activity log is kept and how large it may grow
(`docs/specs/access.md` §3). It applies while Irori runs; the page does not write it. A row
is kept `retain_days` days, but never fewer than `[recorder] retain_days`: history is read back
to say who did what, so the log outlasts it. When the log is over `max_rows`, the oldest rows
go first and a row says so, with the program that wrote most of what was kept.

If `bind` is already in use when Irori starts, it listens on `bind_fallback` instead (or, if none
is set, on the first free port just above `bind`, up to nine ports higher) and logs a warning with
the address it actually chose. `--bind-fallback` and `IRORI_BIND_FALLBACK` say the same as this
setting. Setting `bind_fallback` equal to `bind` locks the port: Irori tries only `bind` and fails
loudly if it's taken, never stepping — the way to keep a fixed published and health-checked port
(e.g. the dev container) on the address everything expects.

Irori answers http and https on the same port, told apart by the first byte a client sends. Nothing
is redirected, so a browser keeps the address it uses and sees no warning, and a tunnel or a script
on the same machine can keep using http. The Android app uses https: it knows the certificate from
the QR code (§3.10), and sends nothing to a device that shows another one.

`tls` (also `--tls`, `IRORI_TLS`) answers https only, so the password and the session cookie always
travel encrypted and the cookie is marked for https only. It is off unless asked for. The
certificate is `tls/cert.pem` with its key `tls/key.pem` in the data directory:

- If neither is there, Irori makes its own the first time, for this machine's names and
  addresses, and keeps it. No browser has heard of a certificate a home makes for itself, so the
  browser warns once and asks to be told it is fine. What travels is encrypted either way.
- A certificate a browser does trust (from a private CA, or a DNS-validated one) goes in the same
  two files and is used as it is. With `tls`, a certificate that can't be read, or a key that
  doesn't go with it, stops Irori from starting and says which file; it never falls back to plain
  http. Without `tls`, Irori says so in its log and answers http only.

Without `tls`, a browser that uses http over the network sends passwords in the clear, and Irori
says so in its log when it starts.

`log_level` decides how much Irori says, and it is read once at startup: a quiet instance has less
in its log to read, including in the log window on the Settings page, which shows the same lines
Irori wrote rather than a filtered copy of them. Nothing else chooses a level of its own — there is
no per-extension level, and an extension logs at its own process's default, which Irori passes on
verbatim. `--log-level` and `IRORI_LOG_LEVEL` say the same as this setting; `debug` is where every
device and state change shows up.

`[devices] new` (`"ask"` or `"add"`) is from when a found device could join the home on its own.
It no longer does anything: a device joins when a person adds it (§3.2). An `irori.toml` that
still says it is read as usual, and Irori logs once that the setting is no longer used.

### 3.6 `extensions/<id>.toml`

An extension's settings that aren't secret. Irori writes a header comment saying so when it
creates the file.

```toml
# extensions/helpers.toml
[toggles.guests_are_over]
name = "Guests are over"
initial = false
```

The extension receives this file **joined** with its table in `secrets.toml` (§3.4), as one table,
checked against its own config type. A key present in both is a mistake: the secret wins, so a
password isn't silently replaced by a placeholder, and the clash is logged once, naming the key
but not its value. Changing either file restarts the extension (ROADMAP D34). A file for an
extension that isn't installed is kept and does nothing.

Unlike `secrets.toml`, this file is meant to be committed, and the API reads it: an endpoint that
edits it does so on behalf of the extension it belongs to — the helpers endpoints write
`extensions/helpers.toml` — never as a general "write any extension's settings" call.

**Helpers** keep their definitions here: values Irori keeps itself rather than a device
reporting them. Each kind has its own table, keyed by the id its entity gets, and every helper
is an ordinary entity of a kind Irori already has, with no device:

| Table | Entity | Settings beside `name` | Until it's set |
|---|---|---|---|
| `[toggles.<id>]` | `switch.<id>` | `initial` | off |
| `[numbers.<id>]` | `number.<id>` | `min`, `max` (both required), `step` (1), `unit`, `mode` (`slider` \| `box`), `initial` | its `min` |
| `[counters.<id>]` | `number.<id>` | `initial` (0), `step` (1), `min` (0), `max` (1,000,000) | its `initial` |
| `[selects.<id>]` | `select.<id>` | `options` (required, 1–256), `initial` | its first option |
| `[texts.<id>]` | `text.<id>` | `min_length` (0), `max_length` (255), `initial` | empty |
| `[buttons.<id>]` | `button.<id>` and `event.<id>` | none | has no value |
| `[dates.<id>]` | `date.<id>` | `initial` (`2026-10-14`) | unknown |
| `[times.<id>]` | `time.<id>` | `initial` (`06:45`) | unknown |
| `[datetimes.<id>]` | `datetime.<id>` | `initial` (`2026-10-14T06:45:00Z`) | unknown |
| `[timers.<id>]` | `timer.<id>` and `event.<id>` | `duration` (seconds; 0, the default, means it's told each time), `restore` (on) | idle. Its event says `started`, `paused`, `cancelled` and `finished`. One that ran out while Irori was down finishes as Irori starts, and says so, unless `restore = false` |
| `[schedules.<id>]` | `schedule.<id>` | `mon` … `sun`, each a list of `["07:00", "09:00"]` times; `24:00` ends one at midnight | its week, read on the home's clock (`home.toml`), or this machine's until the home says where it is |
| `[lists.<id>]` | `todo.<id>` | none | empty. Up to 200 items, done ones included, each up to 255 characters, and 64 KiB together (about 80 of the longest in Japanese); items and what is ticked off are kept through restarts |

**Helpers worked out from other entities.** Each reads its sources (by entity id, and `field`
for one of a source's other values where it says) and comes to an ordinary entity. While it
can't be worked out (a source that isn't there yet, or isn't a number where one is needed), it
is unknown with the reason as its `problem` attribute, which the Helpers tab shows. There is
no template helper.

| Table | Entity | Settings beside `name` | What it is |
|---|---|---|---|
| `[groups.<id>]` | `<kind>.<id>` | `kind` (`light`, `switch`, `fan`, `cover`, `binary_sensor`, `sensor`), `members`, `all`, `of` (sensors: as `[combined]`) | On while any member is (every one, with `all`); a call to it goes to each member |
| `[combined.<id>]` | `sensor.<id>` | `sources` (sensors or numbers), `of` (`mean`, `median`, `min`, `max`, `range`, `sum`, `last`; `mean` if left out) | Their readings as one, in the first source's unit. `last` is whichever changed most recently |
| `[switch_as.<id>]` | `<as>.<id>` | `switch`, `as` (`light`, `fan`, `cover`, `valve`, `lock`, `siren`), `invert` | A switch shown as what it powers. On is on, open, sounding or locked (off, with `invert`). Turning on, opening or locking it turns the switch on, and the opposite turns it off. Anything else (a brightness, a colour, a position) is refused. It is in the switch's room, so a room's lights include it. The switch stays an entity of its own |
| `[thresholds.<id>]` | `binary_sensor.<id>` | `source`, `field`, `above`, `below`, `hysteresis` | On while the reading is past the line, or between the two |
| `[trends.<id>]` | `binary_sensor.<id>` | `source`, `field`, `direction` (`rising`, `falling`), `by`, `over` (seconds) | On while it changed by at least `by` over the last `over` |
| `[meters.<id>]` | `sensor.<id>` | `source`, `every` (`quarter_hour`, `hour`, `day`, `week`, `month`, `quarter`, `year`) | What a counting reading went up by since the period began on the home's clock; a device's count starting again is followed. Kept through restarts |
| `[integrals.<id>]` | `sensor.<id>` | `source`, `field`, `per` (`second`, `minute`, `hour`) | The area under the reading, trapezoid by trapezoid: W into Wh. Kept through restarts |
| `[derivatives.<id>]` | `sensor.<id>` | `source`, `field`, `per`, `over` | How fast it changes, per `per`, over the last `over` seconds |
| `[statistics.<id>]` | `sensor.<id>` | `source`, `field`, `of` (`mean`, `min`, `max`, `median`, `change`), `over` | Over the last `over` seconds; the mean counts each reading for as long as it held, the median is the middle reading, and the change is the last reading less the one the window started from |
| `[history.<id>]` | `sensor.<id>` | `source`, `is` (`true`, `false` or a text), `measure` (`time` in hours, `count`, `ratio` in %), `over` | Since midnight at home, or over the last `over` seconds |
| `[mould_risk.<id>]` | `sensor.<id>` | `indoor_temperature`, `indoor_humidity`, `outdoor_temperature`, `calibration_factor` (1 or more) | The relative humidity, in %, at the coldest spot of an outside wall: the room's air cooled to it without losing water (the Magnus formula). The spot is `outdoor + (indoor − outdoor) / calibration_factor`, the factor measured once on a cold day. From about 70 % mould can grow. Home Assistant's mould indicator |
| `[room_thermostats.<id>]` | `climate.<id>` | `valves` (climate entities), `room_temperature` (a sensor in °C), `windows` (binary sensors, on while open), `heater` (a switch), `min_interval` (seconds; 600 if left out), `window_delay` (seconds; 30 if left out) | One thermostat for a room's radiator valves, off or heat with one target (5 to 30 °C, kept through restarts). It acts on its own, unlike the others: see below. Home Assistant's Better Thermostat |

**A room thermostat steers its valves itself.** A radiator valve measures the air right beside
the radiator, which is warmer than the room. The room thermostat sets each valve to the target
plus how much warmer the valve reads than the room sensor, rounded to the valve's step and kept
within its range. So the room, not the radiator, reaches the target.

- **Batteries.** A valve's target is sent only when the wanted target is three quarters of a step
  or more from the valve's (so readings on a rounding edge don't move it back and forth), and a
  correction (the room's reading moving) at most once per `min_interval` per valve. A target a
  person sets goes at once, and so does a correction that replaces one worked out from a reading
  not reported since Irori started (it may have been older than the others). The same write is
  not sent again within a minute, while the valve has not reported it yet.
- **Windows.** While any window is open, the valves are turned off at once and the heater with
  them, and the thermostat's `problem` names the window. When all are closed, the valves heat
  again. A window counts only once it has been open `window_delay` (30 seconds unless
  said; acted on within a minute), so a door walked through doesn't wake the valves. A target set while a
  window is open goes when it closes.
- **Heater.** The heater switch is on while the thermostat heats and a valve asks for heat: its
  `hvac_action` says heating, or, for a valve that doesn't say, the room is 0.3 °C or more below
  the target. Several room thermostats can name one heater: it is on while any of them asks, and
  off once none does. It is switched at most once a minute, whichever room it is for.
- **A heater let go of.** When the last thermostat with a heater is deleted, or given another
  heater, Irori turns the old one off, trying again until it says it is off, and then leaves it to
  people. The valves are left as they were set, and go on by their own sensors. While the helpers
  don't run (Irori is stopped, or `helpers.toml` has a mistake in it) nothing is switched, so a
  heater stays as it was: a boiler needs its own safety limits.
- **No room reading.** While the room sensor is unavailable or has no number, the valves get the
  plain target and keep the room by their own sensors, as they would without this helper; the
  `problem` says so. A correction already sent is taken back as soon as the valve has had a minute
  to report it, without waiting `min_interval`. A valve that can't be reached, or is no longer in
  the home, is left alone, named, and asks for no heat. A valve can be in one room thermostat only.
- **Off.** Turned off, it turns the valves and the heater off.

Windows are a week at most. Helpers that read each other in a ring are refused, naming the
ring. Their unit follows the source's where it has one (`Wh` from `W`, `°C/h`).

```toml
[numbers.evening_brightness]
name = "Evening brightness"
min = 0
max = 100
unit = "%"

[counters.doorbell_today]
name = "Doorbell rings today"

[selects.house_mode]
name = "House mode"
options = ["home", "away", "asleep"]

[buttons.movie_time]
name = "Movie time"
```

- **One name.** `name` is the helper's one name: renaming the entity from the UI rewrites it
  here, not in `entities.toml`, so there's no second name (D36).
- **The value isn't here.** `initial` is what it is before anyone has set it; after that, the
  value it was left at is kept in the extension's private storage (`protocols.md` §5) through
  restarts. Removing a helper removes its entity and forgets its value. A kept value the helper
  can no longer have (its range was narrowed, the option taken away) is dropped, and it's at
  its `initial` again.
- **A counter is a number.** `number.increment` and `number.decrement` count it by its `step`,
  or by `by`, stopping at `min` and `max`; the core works those out for every number
  (`protocols.md` §7.1). `number.set_value` puts it back.
- **A button is two entities**, because pressing and having been pressed are different things
  (`entities.md` §5.3): `button.<id>` is pressed, from a page or a flow, and `event.<id>`
  reports `pressed` each time. A flow starts from the event.
- **Two helpers can't be one entity.** A number and a counter with the same id would both be
  `number.<id>`; the file is refused, naming both.
- A helper that's wrong (a `min` above its `max`, an `initial` it can't be) stops the helpers
  from starting, with the reason in their log; the API and the page check before writing.
  `POST /api/helpers/<table>/check` checks one without writing anything and says what it
  would make (`{id, entities, taken}`) or why it couldn't be; the page's builder asks it as
  the helper is filled in, as a form or as the JSON of one table entry with its kind under `helper` (a group
  has a `kind` of its own).
- **A helper can be seen before it's made.** `POST /api/helpers/<table>/preview`, with the same
  body (a name isn't needed), answers `{entity, states, computed}`: one worked out from other
  entities is played over its sources' last day as though it had been running, asked again at
  each change and every ten minutes, so a page can draw what it would have said; one a person
  sets is the state it would start in. Nothing is written.
- **The assistant can fill one in, not make one.** In the builder its scope is `helpers`: it
  can list the home's entities and helpers and read every kind's settings, and
  `propose_helper` checks a helper the same way and hands it to the builder. The person changes
  what they like and presses Create; nothing is written before that.

### 3.7 `floorplan.toml`

The home as a drawing, **a floor at a time**. Nothing discovers this — no protocol can tell
Irori where a wall is — so it is authored intent from end to end, and it lives here rather than
in the database with the rest of it.

```toml
[[floors.ground.walls]]
from = [0, 0]
to = [500, 0]
thickness = 20

[[floors.ground.walls.openings]]
kind = "door"       # "door" or "window"
at = 250            # centimetres along the wall, from its `from` end, to the middle of the hole
width = 80

[[floors.ground.walls.openings]]
kind = "door"
at = 420
width = 90
side = "right"          # optional: which side it opens to, looking from `from` to `to`
hinge = "far"           # optional: which end of the gap a door hangs from
sensor = "binary_sensor.front_door_contact"   # optional: says whether it's open

[[floors.ground.areas]]
area = "kitchen"
points = [[0, 0], [300, 0], [300, 250], [0, 250]]
label = [0, -40]        # optional: how far the room's name is drawn from its middle
tint = "sky"            # optional: the colour its floor is washed with

[[floors.ground.devices]]
device = "demo_lamp"
at = [120, 90]

[[floors.ground.devices]]
device = "demo_mmwave_sensor"
at = [0, 150]
facing = 0              # optional: which way a directional sensor points, in degrees
field_of_view = 100     # optional: how wide it sees, in degrees

[[floors.ground.devices]]
device = "demo_hall_switch"
at = [300, 40]
copy = true             # optional: a second marker for a device placed elsewhere
icon = "ceiling_light"  # optional: drawn as this instead of what its kind would get

[[floors.ground.devices]]
entity = "switch.guests_over"   # a helper: an entity with no device, placed as itself
at = [40, 40]
```

Keyed by the **floor's id** from §3.1, because a plan *is* the plan of a floor: a house with an
upstairs has two of them, drawn one over the other. A home nobody has divided into floors has
nowhere to draw until it has one, which is a question with an obvious answer rather than a reason
for a second shape of file.

Every measurement is a **whole centimetre**, and a point is `[x, y]` — x rightwards, y downwards,
from an origin that is wherever whoever drew it started. Whole numbers because a plan has to
compare equal to itself (the core skips work when settings haven't changed, which floats can't
promise), and because round numbers diff cleanly in the git repository this directory is meant
to live in. A centimetre is finer than anyone draws a house.

An **opening is part of the wall it is cut into**, not a thing beside it, so it is placed by how
far along that wall it is. Moving a wall carries its doors with it, deleting a wall takes them
too, and a door can never end up floating next to the wall it belongs to. `thickness` is drawn,
not structural: it decides how heavy the line looks, and defaults to 10 cm.

An **area is given a shape here, not defined here.** Rooms are made in `areas.toml` (§3.1); this
only says where one is, as a closed run of corners — the last joins back to the first, so the
file can't disagree with itself about where the room closes. A room with no shape is simply not
drawn. The same room may be traced on more than one floor (a stairwell, a double-height hall),
but only once per floor: a room in two pieces on one floor is a room somebody drew twice.

A room's **name is drawn at the middle of it** unless `label` says otherwise: an offset, in
centimetres, that the name is drawn from the middle by. It is an offset rather than a place of
its own so a name somebody dragged travels with the room — stretch a wall and the label stays
where it was put, relative to the room it belongs to. Omitted, the label sits at the middle, and
a plan written before the field existed reads the same way.

A room's floor is **washed with a colour**, and `tint` says which: one of `ember`, `moss`,
`slate`, `sand`, `plum`, `teal`, `rose`, `sky`, `olive` or `stone`. A name rather than a colour
value, because the plan is drawn on paper by day and on slate by night and the page decides what
each name looks like on either. Omitted, the room wears a colour picked from its id — the same
one every time — which is what every room did before the field existed. A binary older than the
field refuses a plan that carries it, as it refuses any field it doesn't know.

A device is placed by its id, the same one `devices.toml` uses. An entry for a device that isn't
in the home right now is **kept and simply not drawn** (§4), as is an entry for a floor or room
that has since been removed — a device unplugged for a week comes back to the spot it was put in,
and making a deleted floor again brings its drawing back.

A **helper** has no device, so it is placed by its entity id instead: `entity` in place of
`device`. Every entry names exactly one of the two.

A device is placed **once** in the whole home, because it is in one place. A switch that drives
several ceiling lights can still be drawn over each of them: every marker after the first says
`copy = true`. A copy shows and controls what the original does, but only the original says
which room the device is in when the plan is saved (below). When the original is taken away in
the editor, the first copy becomes the original.

`icon` draws a marker as something other than what its kind would get — that switch drawn as the
light it powers. One of a fixed list of names (`ceiling_light`, `garage_door`, `washer`, …; the
whole list is `Glyph` in `schemas/floorplan.schema.json`); a name rather than a drawing for the
reason `tint` is one. Each copy has its own.

A door or window can say **which way it opens and whether it is open**. `side` is the side of
the wall it swings to, `"left"` or `"right"`, standing at the wall's `from` end and looking
towards `to`; left when it isn't said, which is how every door was drawn before the field
existed. `hinge` is the end of the gap a door hangs from, `"near"` (the `from` end, and the
default) or `"far"` — or `"overhead"` for a garage's sectional or up-and-over door, which runs
up into the room on tracks towards its `side` instead of swinging; a window is hinged at both
jambs, so it has no use for it. `sensor` is the id of what says whether it is open: a contact
sensor on it (a `binary_sensor` whose `on` means open), or the `cover` that drives it — a garage
door's opener — which is open unless it says `closed`. With one, the plan
draws the door or window open and shut as the sensor says, and a radar's field goes through a
door only while it is open. Without one it is drawn shut, and a radar doesn't see through it — a plan shouldn't claim a door is open that nothing
says is. A `sensor` that names an entity no longer in the home is kept and not obeyed (§4), and
none of the three is written when it holds its default.

A device that **looks in one direction** — an mmWave presence sensor on a wall — can be aimed.
`facing` is which way it points, in whole degrees clockwise from the plan's +x axis as the plan
is drawn: `0` is rightwards, `90` is down the page, `0` to `359`. `field_of_view` is how wide it
sees, `20` to `180` degrees, and is 100 when `facing` is set and it isn't. Both are authored for
the same reason the walls are: a radar reports that someone is 1.8 m away, and nothing it reports
says which wall it was screwed to. The page uses them to draw what the sensor can see — stopped
by walls, let through by open doors — and where in it the target is. Left out, the device is drawn as
a point that looks nowhere in particular, which is what every plan written before these fields
existed says.

Some rules are enforced rather than warned about, because breaking any of them leaves a plan
that can't be drawn at all: a wall must have some length (a wall with none has no direction, so
its openings have nowhere to sit), an opening must fit inside its wall, a room's shape needs
at least three corners, a `facing` or `field_of_view` must be inside its range, a device entry
names exactly one of `device` and `entity`, and only one entry for each is not a `copy`. A file that breaks one is rejected whole, like any other unparseable file
(§6), and the UI is held to exactly the same rules. A refusal says which floor it is about,
because that is the first thing anybody needs in order to go and look.

The Floorplan page **replaces the whole file at once** when somebody presses Save, rather than
editing a wall at a time. The editor works on a copy while it is being drawn, so a half-finished
room never reaches the file and Cancel is simply never sending it.

**Saving a plan also answers `devices.toml`.** A device drawn standing inside a room is a person
saying which room it is in, so the save puts it there (§3.2, `area`). A plan that knew and didn't
say would be a drawing rather than part of the home. Two limits, and they are the point:

- A **deliberate** `area = false` is never overruled. That answer exists so that a guess — the
  device's own `suggested_area` — can't put the device back, and a dot standing on a floor is
  another guess. Only `area` that is absent, or names some other room, is changed.
- A room that isn't in `areas.toml` is not used, the same as anywhere else a missing reference
  is kept rather than obeyed (§6).

The save says how many devices it moved, so a write to a second file is never silent.

### 3.8 `assistant.toml`

Which model answers questions about the home. Absent means the assistant is off. The file is
read by the assistant in the `irori` binary, not by the shared loader in `irori-config`, and a
file that does not parse is logged and treated as absent.

```toml
mode = "off"            # the default connection: "off", "local", "cloud", or "subscription"
connections = []        # the connections that are set up, such as ["local", "cloud"]
instructions = ""       # what the assistant is told to keep to, in your words; left out when empty

[local]
tag = "qwen3:1.7b"      # an Ollama library tag; this one is the default
context = 4096          # tokens of conversation the model is loaded with room for

[cloud]
preset = "openai"       # "openai", "anthropic", "grok", or "compatible"
base_url = "https://api.openai.com/v1"
model = ""

[subscription]
model = ""              # a Claude Code alias such as "sonnet", or a full name; empty is its default
```

You can set up one connection of each type: a model on this machine, a cloud model and Claude
Code. `connections` lists them. `mode` names the default one. A file with no `connections` has
one set-up connection, the one in `mode`. `mode = "off"` turns the assistant off and empties the
list. The settings of each connection stay, so that each one can be set up again, one at a time.

Each chat has a list to select the connection, when more than one is set up, and a list to select
the effort, when the model has effort levels. The browser keeps the two selections. Everyone who
can ask a question can use each set-up connection, which includes a cloud model that costs you
money. When the selected connection is not ready, the question fails with the reason. Irori never
sends it to a different connection, so a question meant for this machine does not leave the
house. With no effort selected, Irori sends no effort and the model uses its own default.
Irori knows the effort levels of these models:

| Connection | Effort levels |
|---|---|
| Claude Code | `low`, `medium`, `high`, `xhigh`, `max` |
| `anthropic` | the levels that Anthropic reports for the model |
| `grok` | `low`, `medium`, `high` for Grok 4.5 to 4.7; `low`, `medium` for Grok 4.3 |
| Ollama | the levels that Ollama reports for the model; most small models have none |
| `openai`, `compatible` | none |

With an effort selected, an Anthropic answer can be up to 16000 tokens long, because thinking is
part of that length.

`local.tag` is a name Ollama already understands (`qwen3:1.7b`, any other tag from the
Ollama library, or `hf.co/<user>/<repo>` for a GGUF on Hugging Face). The address of a model's
page is accepted and stored as the tag it is the page of. Irori does not ship the weights or
Ollama. It talks to the Ollama listening on `127.0.0.1:11434`. If none is, Settings can
install one: Ollama's own release, checked against its published checksum, unpacked into
`ollama/` in the data directory and run from there as `ollama serve` on this machine only,
with its models in the same directory. What it says goes to `ollama.log` beside it, which
Settings shows as the model log. Uninstalling removes that directory. An Ollama you
installed yourself is used as it is and never removed. Unpacking needs `tar`, and `zstd` on
Linux. A tag that is larger than the free memory on the machine can be downloaded and still
not be used.

The `subscription` connection sends questions to Claude Code, the `claude` program, on the Irori
machine. Claude Code is signed in to your Claude plan. Irori starts the program and reads its
output. Irori does not read, copy or keep the Claude sign-in. Irori does not connect to
Anthropic. Irori turns off the tools of Claude Code. It describes its own tools in the prompt and
runs them itself, with the same permission checks as for other models. Each round starts one
`claude -p` process. The process saves no session and starts in the empty `claude/` folder of the
data directory. Irori removes `ANTHROPIC_API_KEY` and similar variables from its environment, so
that your plan pays and not an API key. The question goes to standard input.

Irori looks for `claude` in `IRORI_CLAUDE_PATH` if that variable is set, and then nowhere else. If
it is not set, Irori looks in the search path, then in `~/.local/bin` and `~/.claude/local`. You
need version 2.1.248 or later. You sign in yourself with `claude auth login`, in Irori's terminal
or in another terminal. Settings shows one of these states: not found, too old, not signed in, or
ready. If Irori does not find Claude Code, Settings can install it. Settings first shows the
steps. After you confirm, Irori downloads `https://claude.ai/install.sh` and runs it with `bash`.
The installer puts Claude Code in `.local/bin` of the Irori user account. This works on macOS and
Linux only.

These limits apply. You cannot draw a floor from a picture or a PDF, because Irori sends only
text. Claude Code must be on the Irori machine. You cannot set sampling parameters. In Docker,
Claude Code must be in the image or in a volume. You must sign in as the Irori user account. The
sign-in is lost if you replace the container, unless you keep the home folder of that account.
Use this mode only for yourself. The Anthropic terms for your plan apply, and so do its usage
limits.

`local.context` is how many tokens the model holds at once: the picture of the home it is
handed, the conversation so far, and its answer. It is between 2048 and 262144, and a model is
never loaded with more than it says it was made for. The memory a model takes once loaded
grows with it. A model on this machine is handed the same as a cloud model: the same picture
of the home, the same tools, and the same conversation. What does not fit in its context is
dropped from the start by Ollama, so a small context suits only short questions. Changing it while the model is
in memory loads the model again, and is refused, with nothing written, if it would no longer
fit. After each answer Irori keeps how many tokens that answer took (the provider's own
count, or about four characters a token where it gives none), and a chat shows it: as a share
of the context for a model on this machine, and as a count for a cloud model, whose context
is its provider's to know.

`instructions` is text of your own, at most 4000 characters, put in front of every question in
every conversation: how to answer, what to call things, what you care about. It changes what
the assistant says and nothing it can do. For a model on this machine it comes out of the
context.

`cloud` is an endpoint. `openai` and `grok` and `compatible` speak the OpenAI chat API.
`anthropic` speaks Anthropic's. An empty `base_url` is filled from the preset (`compatible`
has none). The API key is not in this file. It is `api_key` under `[assistant]` in
`secrets.toml` (§3.4), written owner-only, and no request reads it back.

Settings suggests a `model` from the provider's own list, and links to the page where the
provider's keys are made (none for `compatible`). The list is asked for by Irori, not the page,
with `POST /api/assistant/models` (owner only): the card's `preset`, `base_url` and a typed
`api_key`, each optional. Irori asks `GET {base_url}/models` with the key as a bearer token, or
`GET {base_url}/v1/models` with `x-api-key` and `anthropic-version` for `anthropic`, and answers
`{"models": [...]}` with the ids it got back. The request carries the key and nothing of the
home, and follows no redirect. The saved key is sent only to the preset and endpoint it was
saved with; for another, with no key typed, nothing is asked, except a `compatible` endpoint,
which is asked with no key. A provider that refuses, can't be reached, or answers with
anything else is an empty list, and the model is typed as before.

### 3.9 `home.toml`

Where the home is, and what time it is there. Two answers only a person can give, and what the
clock in an automation is read by: a time of day needs the time zone, and the sun needs the
location as well ([rules.md](rules.md) K13).

```toml
time_zone = "Europe/Brussels"     # an IANA name

[location]
latitude = 50.84671               # degrees north, -90 to 90
longitude = 4.3525                # degrees east, -180 to 180
label = "Brussels, Belgium"       # optional: what it was found as, for a person to read
```

The time zone is the part that's needed, and the location is optional: a zone with no location
is a home with time triggers and no sun triggers. A location with no zone is the one thing the
page won't save, since nothing could be worked out from it; the welcome and the Settings row
both lead with the zone, filled in from the browser's own, and offer the map after it.

- Coordinates are kept to five decimals, about a metre. Finer than that is noise that makes the
  file diff badly.
- `time_zone` must be a zone Irori knows. The database of zones is compiled into the binary (and
  into the Automations engine), so "07:00" never depends on what the machine has installed. A
  name that isn't one is refused by the page with the reason; in a hand-edited file it is logged
  by the engine, and time triggers stay off until it is put right.
- This is the file Irori writes, and `irori.toml` is still the one it only reads (§3.5): the
  setting that opens Irori to the network must stay out of reach of the page.
- A change is picked up like any other, and the core tells every engine that reads the
  registry, so a time trigger moves with the zone it is read in without a restart.

The Settings row for it has a map. The map's tiles, its address search and the lookup of a
point's time zone are fetched by the **browser** from the internet (OpenFreeMap, in its
Positron style on the light page and its Dark style on the dark one, drawn by MapLibre GL JS;
Nominatim; Open-Meteo); Irori itself asks nobody. They are extras: with no internet the coordinates are
typed and the zone is picked from a list.

MapLibre is the one script the page loads that isn't Irori's own, and only when a map is
shown. It comes from a CDN at a pinned version and is checked against a hash written into the
page (subresource integrity), so what runs is that release or nothing.

### 3.10 `users.toml`

The people allowed in, and what each may do.

```toml
[users.nico]
name = "Nico"
role = "owner"        # "owner" or "user"

[users.guest]
name = "A guest"
role = "user"

[users.leo]
name = "Leo"
role = "user"
areas = ["leos_room", "hall"]   # only these rooms; left out, the whole home
```

Keyed by the person's id, which is made from their name when they are added and is what a
command they send is attributed to (`Origin::User`).

| Role | May |
|---|---|
| `owner` | Everything, including who else is let in. |
| `user` | See the home (or only their `areas`, below) and control devices; ask the assistant; change their own name and password. Nothing that changes how the home is set up: no updates (`update` entities take no command from a user), no logs, no tokens, no backups. May be given only some rooms (`areas`, `docs/specs/access.md`). |

**`areas`** is the list of room ids (`areas.toml`) a user has. Left out, they have the whole home;
`[]` is a person with no rooms, who is let in and sees nothing; an owner has none, and a file that
gives one is rejected whole. The page and the API refuse a room that isn't there; in a hand-edited
file an unknown room is kept and warned of once, and means nothing until a room with that id exists.
Removing a room from the page, the CLI or the API takes it off everybody's list in the same breath,
so a room made again under the same name is a new room to them; **a room deleted by editing
`areas.toml` has to be taken out of `users.toml` by hand too**. What having rooms means is
`docs/specs/access.md`.

**Passwords are not here.** This file is meant for git. Each person's password is kept as an
argon2id hash in `secrets.toml`, under `[users.passwords]`, with everything that makes that file
safe (§3.4). No request reads a hash back, and nothing logs one.

**Everybody has a password.** The owner's is set in the welcome and is what locks the home: from
then on the page shows a sign-in, and every address but the page itself and what it takes to
sign in needs a session. Until then, on a first run, Irori is open to whoever can reach it,
which is why `serve` still binds loopback unless told otherwise.

The rules, held for a hand-edited file and for the page alike:

- A home with people in it has at least one owner. A `users.toml` that has people and no owner is
  rejected whole (§6), since nobody could then put it right from the page; the last owner can't be
  removed or made a user.
- The owner comes first, with a password of at least 8 characters. Everybody added after has one
  of their own. A password is changed, never taken away.
- A home that asks who is there has an owner who can answer: the first password can't be given
  to somebody who isn't one.
- Changing your own password takes the one you have. An owner resetting somebody else's doesn't,
  because they don't know it.
- Wrong passwords are counted per person and per machine they come from, before the password
  is looked at: after five, that machine waits 30 seconds to try that person again. Names that
  are nobody's share one count.
- Signing in is a name and a password, both typed. The page never lists who lives here, and a
  wrong name gets the same answer as a wrong password.

A `users.toml` from before passwords were needed may hold an owner without one. That home is
still open, and the welcome asks that owner for a password the next time the page is opened.

**Forgetting a password** is put right from the machine, not from the page: delete that
person's line under `[users.passwords]` in `secrets.toml`.

- For anybody but the last owner with a password, an owner then sets a new one in Settings.
- For an owner, when no other owner has a password, the page opens on the welcome again and
  asks them for a new one. This holds whoever else still has a password: they keep theirs, and
  can sign in as before. Until the welcome is finished the home has nobody to run it, and
  whoever opens the page first becomes that owner, as on a first run.

Either way, a session is only as good as the password it was begun with. Taking a password out
of the file ends that person's sessions, and setting the owner up through the welcome ends
everybody's, and revokes every access token, so a browser signed in under the forgotten password (a lost phone, say) is out, and a program that had a token from before is out with it.

Sessions are not config. A sign-in is a cookie (`HttpOnly`, `SameSite=Strict`, 30 days, and
`Secure` when Irori serves https or the visitor came through Cloudflare, §3.5) whose
SHA-256 is kept in the database, so it survives a restart and can't be turned back into a cookie
by somebody who reads the file. Because a cookie goes along with a request whoever wrote the page
that made it, every change in a locked home must also carry the `x-irori-ui: 1` header, which only
Irori's own page sends. Tokens for other programs are kept the same way, beside sessions
(`docs/specs/api.md`).

**A phone is signed in by a code.** Settings → Phone app draws a QR code for the Android app, with a
sign-in code in it that the app trades for a session of its own ([api.md](api.md) §3.1). Whoever is
signed in can make one, for themselves alone. It is as good as their password while it lasts, so:

- it is 32 random bytes, works once, and lasts five minutes;
- each person has one: making another, on any screen, replaces it, and **Cancel code** ends it;
- it ends with the session it was made from: signing out, or a changed password, ends both. The
  session the phone got is its own, and ends as any other does;
- only its SHA-256 is kept, in memory, so a restart ends it too.

### 3.11 `handovers.toml`

Devices that stepped aside for another way of reaching the same hardware: usually a device first
tried through a bridge (Home Assistant) and then handed over to the extension that reaches it
directly ([protocols.md](protocols.md) §6.1, [api.md](api.md) §3).

```toml
[handovers.homeassistant_5f1c0e]
to = "esphome_aa_bb_cc_dd_ee_ff"
at = "2026-11-20T09:30:00Z"

[handovers.homeassistant_5f1c0e.entities]
"switch.homeassistant_5f1c0e_plug" = "switch.esphome_aa_bb_cc_dd_ee_ff_relay"
"sensor.homeassistant_5f1c0e_power" = "sensor.esphome_aa_bb_cc_dd_ee_ff_power"

[handovers.homeassistant_5f1c0e.unique_ids]
"switch.homeassistant_5f1c0e_plug" = "switch.kitchen_plug"
"sensor.homeassistant_5f1c0e_power" = "sensor.kitchen_plug_power"
```

Each key is the device that stepped aside. `to` is the one that took over, `entities` which of its
entities stands for which of the other's, and `at` when. `unique_ids` is what the stepped-aside
device's extension calls each of those entities, which is how its history is asked for once they
are out of the registry; a handover written without it borrows nothing. A device handed back also
has `since`: when it had itself stepped aside before. The file is written only once a device has been handed
over, so a home that never did has none, as before. It is its own file rather than a field in
`devices.toml` so that an earlier Irori, after a rollback, still reads `devices.toml`.

While a device is listed here:

- It is out of the home (it has no row in `devices.toml`) and is not offered under
  **+ Add device**.
- Its history is kept rather than deleted, as removing it would ([§3.2](#32-devicestoml)). From
  `since` (or the start) until `at`, the history of an entity listed under `entities` is shown as
  that of the entity standing for it, in place of what that one recorded meanwhile. So a device
  handed over and back shows what each connection recorded while it had the device.
- Its row in `entities.toml` stays, so handing it back finds its entities' names.

Handing over is refused, with the reason, while the device taking over can't be reached (its
extension isn't running, or one of the entities that would stand for the other's is unavailable),
while an automation, a helper or a door or window on the floorplan names an entity with nothing to
stand for it, and while an automation would no longer check once rewritten (a number compared with
text, say). Entities stand for each other only when they are the same kind and class and their
readings are of the same type in the same unit ([api.md](api.md) §3).

Handing over first rewrites the automations and helpers that name the other's entities to name the
ones standing for them. Then, in one edit:

- The device that takes over gets the other's name, description and room. The other's win over any
  it had, and a room the other was deliberately in none of stays none.
- Its entities get the names a person gave the other's.
- The other's spot on the floorplan becomes its spot: a marker it had of its own becomes a second
  marker. A door or window the other's entity said was open is told by the one standing for it.
- The other's row in `devices.toml` goes.
- The handover is written here.

Handing back is the same the other way round, with the pairs written here. The device that took
over steps aside and is listed here in turn, and the first one's entry goes. It is done from the
device's page, and only while the device that stepped aside is still found by its extension. That
device is added back to the home first, beside the one handing it back, and only then are the
automations rewritten to name it. So if a step fails part way, every automation still names a
device in the home, and the device's page offers to finish.

What handing back restores, and what it doesn't:

- It restores the name, room, description and floorplan spot the device has now. Changes made
  while it was handed over go back with it.
- The device that took over keeps no settings of its own from before. It had the other's name and
  room while it stood for it, and once it steps aside it is out of the home, listed here, until it
  is handed over to again.
- Nothing is changed in Home Assistant, whichever way: its own automations on the device keep
  running there.

Editing this file by hand changes only what is listed, never the automations. Removing either
device, or uninstalling either one's extension, drops its handover from this file. The other
device is then a found device again, offered under **+ Add device** with no name or room of its
own. Automations that named the removed device's entities go on naming them, as with any removed
device ([§4](#4-what-a-decision-is-attached-to)).

What a bridge kept from before Irori ([protocols.md](protocols.md) §5.7) is the device's history,
whichever way Irori reaches it: while the bridge is installed, the entities standing for the
stepped-aside device's borrow it as that device's did, asking the bridge by `unique_ids`.

Uninstalling the extension of the device that stepped aside is how a move ends: tried through Home
Assistant, handed over to Irori's own extensions, then Home Assistant uninstalled. The device that
took over keeps everything it had, and so does its history:

- What the one that stepped aside recorded while the other stood for it (from `since`, or the
  start, until `at`) becomes the history of the entities standing for its own, changes and hourly
  summaries both, in place of what those recorded meanwhile.
- What the bridge lends of them is read before it goes, as far back as Irori ever asks (a week of
  changes, a year of hourly summaries), and kept as Irori's own from before its record begins.
  Hourly summaries the owner imported before ([api.md](api.md)) go back further, and are part of
  what the first point keeps, unless the device was handed over, handed back and handed over
  again. Then the first point starts at `since`, and what was imported before that stays under the
  entity that stepped aside, where nothing shows it. To keep it, import again for the entity that
  took over, before uninstalling.

So their charts look as they did before the uninstall. Nothing can be handed back after that.

## 4. What a decision is attached to

**A device** is attached to its id. A device's id is made from its protocol and the
protocol's permanent handle for it — `esphome_34_98_7a_2b_09_00` from `esphome` and the MAC
address — and from nothing else, so it's the same after every restart and whatever the device is
called. Handles that slug to the same id (differing only in case or punctuation) are refused
rather than numbered in arrival order; a handle too long for an id keeps its start and gains a
hash of the whole.

**An entity** is attached to `<protocol>/<unique_id>`, which for an ESPHome entity is the id
`docs/specs/protocols.md` §4 defines. An entity id is readable (`sensor.<device id>_temperature`)
and built from what its protocol calls it, so the protocol's handle is the one thing that
can't drift from it.

An entry for something Irori has never seen is kept, not dropped: a device that is unplugged for
a week comes back to the name it had. Nothing warns about it, because "the device is off right
now" and "this entry is stale" look identical from here.

## 5. Precedence

| Field | Wins |
|---|---|
| Device name | yours, else the protocol's — shown alone, never beside the other |
| Device description | yours; protocols don't set one |
| Entity name | yours, else the protocol's, else the device's name |
| Device area | yours (a room, or a deliberate none), else an existing area whose name matches the device's `suggested_area` |

`suggested_area` is what the device says about itself — ESPHome's `area:`, for one. Irori
**never creates an area from a suggestion**: config changes when a person asks, not when a device
appears on the network. A suggestion that matches a room you already made is used, and a
suggestion is re-checked whenever areas change, so making a room named "Kitchen" quietly collects
the devices that were asking for it all along.

An extension can **propose** floors and rooms too ([protocols.md](protocols.md) §6.9): a bridge to
Home Assistant knows that home's floors and areas. That's still not Irori making them: the owner
is asked ("Bring over Home Assistant's 13 rooms and 3 floors"), and accepting makes only the ones
whose names aren't taken, in one edit of `areas.toml`, each room on its proposed floor. Nothing
that exists is renamed, moved or removed. The new rooms then collect their devices as any room
does, and a device somebody placed, or said is in no room, stays where it is.

An entity with no name of its own follows its device's name, and keeps following it after a
rename. Naming the entity stops that.

## 6. Reading and writing

**Hot reload.** Irori checks the files every two seconds and reloads what changed. A file that
doesn't parse is rejected **whole**: the error is logged with the file and the reason, and the
last good version of *that file* stays live. A broken edit never leaves a home half-configured,
and never takes the other files down with it.

**A reference to a room that isn't there is a warning, not a rejection.** Areas and devices are
two files, and saving two files is two moments; rejecting `devices.toml` in the gap would make a
normal edit look like a failure. The entry is kept exactly as written, the device is simply left
unplaced, and it takes its place the moment the area exists.

**Writes are atomic, and a save is all or nothing.** Each file is written to a temporary one in
the same directory and only then renamed over the target, so a reader (or a crash) never sees half
a file. Across files, every temporary is written before *any* of them is renamed: writing bytes is
where a full disk shows up, renaming an existing file on the same filesystem is as close to
infallible as a filesystem gets, so a failure leaves the directory exactly as it was rather than
half-changed — which the next reload would otherwise adopt as if someone had meant it.

**The UI writes these files.** There is no second store: renaming a device in the UI and editing
`devices.toml` by hand are the same operation, and either is visible to the other within the
reload interval. Comments and key order in a hand-edited file are **not** preserved when Irori
rewrites it — a known cost of keeping one source of truth, and the reason the format is kept
flat and boring.

## 7. Not in this spec yet

Named here so the layout has room for them, specified when they are built:

- **More about people** — rooms for a person, an activity log and a user's own automations are
  `docs/specs/access.md` (ROADMAP C28). Tokens for programs that aren't the page are
  `docs/specs/api.md`.
- **Approved permissions** in `extensions/<id>.toml`, and validating it against the extension's
  `config_schema` before it starts (`docs/specs/extensions.md`). Today the extension's own config
  type checks it, and an extension with invalid settings waits for valid ones.
- **An entity in a different area than its device** (`Entity.area_id` already allows it).
- **More on the plan** — furniture, stairs between floors, and an area that spans one without
  being traced on each.
- **More helpers** — a group's brightness and position, and other kinds as they're asked
  for.

## 8. Changes from the roadmap draft

ROADMAP M0.7 sketched the layout. This spec changes it:

- **Device and entity settings get their own files** (`devices.toml`, `entities.toml`), rather
  than living in `areas.toml`. Areas are a handful of lines that change once a year; device
  settings are a line per device and change whenever something is added. Mixing them makes the
  file that is mostly stable look busy.
- **Areas are a table keyed by id**, not a list, so the file can't define the same id twice.

## 9. Open questions

- **The default `./config` is relative to the working directory**, matching `--data`. That means
  `irori run` from two different directories is two different homes. A fixed
  `~/.config/irori` would be less surprising; changing it should change `--data` at the same
  time, so it is deliberately not changed here.
- **Should a stale entry expire?** An entry for a device that has not been seen in months is
  harmless but accumulates. Probably a `irori config prune` in M1.7 rather than anything
  automatic.
