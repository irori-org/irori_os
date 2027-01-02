# Writing an Irori dashboard

This guide is for whoever writes an Irori dashboard: a person or an AI model. The full
specification is `docs/specs/dashboards.md` in Irori's repository. The types are at
`/irori/v1/irori.d.ts` on any Irori server.

## What a dashboard is

A folder with a `dashboard.toml` and a web page. There are no layout rules: draw whatever the
person asks for with HTML, CSS and JavaScript. The page reaches the home only through
`/irori/v1/irori.js`, and only the entities `dashboard.toml` names.

```
living_room/
  dashboard.toml
  index.html
  app.js
  style.css
```

## dashboard.toml

```toml
name = "Living room"
description = "The wall tablet by the sofa: lights, climate and the TV."   # one sentence
icon = "M4 20V10l8-6 8 6v10M9 20v-6h6v6"   # its glyph in Irori's sidebar
bridge = 1
theme = "dark"                 # "auto" (follow the device), "dark" or "light"
entities = ["sensor.living_room_*", "binary_sensor.living_room_*"]   # may read
control = ["light.living_room_*", "media_player.tv"]               # may command, and read
people = []                    # ids of regular users who may open it; the owner always may
```

A pattern is `*` (everything), an entity id, or the start of one followed by `*`
(`light.*`, `light.living_room_*`). Name only what the page needs.

`description` is shown under the name in Irori's list of dashboards. Say in one sentence which
screen it is for and what it shows, so the person can tell it from the others. At most 200
characters.

`icon` is the dashboard's glyph in Irori's sidebar: SVG path data in a 24 by 24 box, drawn as a
1.8-wide line in the sidebar's colour, with no fill. Only path commands and numbers. Draw
something that says what the dashboard is for. Leave it out for a plain glyph.

## Rules the page must follow

The page runs in a sandboxed frame with a strict Content-Security-Policy:

- **No inline scripts.** `<script>` with code inside, and `onclick="…"` attributes, are blocked.
  Put the code in a file (`<script type="module" src="app.js"></script>`) and attach listeners
  with `addEventListener`. Inline `style` attributes and `<style>` blocks are allowed.
- **No internet.** Fonts, scripts, images and styles from other sites are blocked. Ship
  everything in the folder. Draw icons as inline SVG.
- **No storage.** `localStorage`, `sessionStorage`, cookies and IndexedDB are unavailable.
- **No direct API calls.** `fetch("/api/…")` fails. Use `irori.js`.
- Paths are relative to the folder (`app.js`, `img/plan.svg`), except `irori.js`, which is
  `/irori/v1/irori.js`.
- At most 64 text files and 1.5 MB in all. A picture goes in as SVG or as a `data:` URL.

## irori.js

```js
// app.js
import { irori } from "/irori/v1/irori.js";

const hello = await irori.ready();   // { bridge, dashboard: { id, name }, theme, can }
let home = await irori.home();       // { entities, devices, areas, states }

// `record` is the entity's whole state record, like one item of home.states: the light is on
// when record.state?.on is true. Replace that item with it and redraw the entity.
irori.on("state", ({ entity_id, state: record }) => { /* redraw that entity */ });
irori.on("changed", async () => { home = await irori.home(); /* redraw everything */ });
irori.on("theme", (theme) => { /* theme.dark changed */ });

await irori.command("light.living_room_lamp", "turn_on", { brightness: 128 });
await irori.command("light.living_room_lamp", "toggle");
const day = await irori.history("sensor.living_room_temperature");   // last day, oldest first
// How much counters (`state_class` "total" or "total_increasing": energy, water, gas) went up in
// each period. `per` is "hour", "day" or "month". null is a period with no record, not 0.
const use = await irori.totals(["sensor.house_energy"], { since, until, per: "day" });
// { starts: ["2026-01-01T00:00:00+01:00", …], values: { "sensor.house_energy": [8.1, null, …] } }
const src = await irori.picture("camera.front_door");                // a data: URL for <img>
```

### The button to ask for changes

Give the page one button with the attribute `data-irori-ask`, drawn in the page's own style, to
open Irori's assistant beside the dashboard and change it:

```html
<button class="ask" data-irori-ask>Change this dashboard</button>
```

`irori.js` shows it only to somebody who may change the dashboard, an owner, and opens the
assistant when it is pressed. Elsewhere it is
hidden, so leave room for it without counting on it. `irori.ask()` does the same from a script.
The assistant's dashboards always have one.

A call for an entity outside the dashboard's lists, or outside the rooms of the person looking,
is refused with an error. Catch errors and show them on the page.

`irori.js` sets `color-scheme` and Irori's colours as CSS variables on `<html>`, for the
dashboard's theme: `--bg`, `--fg`, `--card`, `--sunk`, `--line`, `--muted`, `--ember` (Irori's
accent), `--warn`, `--error`, `--sans`, `--mono`. Use them to look like Irori, or ignore them and
choose colours of your own. `html[data-theme="dark"]` is set when the dashboard is dark. `html[data-motion="off"]` is set when the person asked for less motion: then
leave out animations and transitions.

## The data

An entity: `{ id, name, device_id?, area_id?, capabilities: { kind, … } }`. The kind is the part
of the id before the dot. Its room is `entity.area_id ?? device.area_id`.

A state record, in `home.states` and in each `state` event:
`{ entity_id, availability: "available" | "unavailable", state, last_changed, … }`. Its own
`state` field is `null` when unknown, else tagged by kind, so a light is on when
`record.state?.on` is true:

| Kind | State | Common commands (`data`) |
|---|---|---|
| `light` | `{ on, brightness?: 1–255, color_temp_kelvin?, rgb?: [r,g,b] }` | `turn_on` (`brightness`, `color_temp_kelvin`, `rgb`), `turn_off`, `toggle` |
| `switch` | `{ on }` | `turn_on`, `turn_off`, `toggle` |
| `sensor` | `{ value }`, a number or text (`capabilities.value_type`); the unit is in `capabilities.unit` when it has one | none |
| `binary_sensor` | `{ on }`: motion, open, wet… by `capabilities.device_class` | none |
| `cover` | `{ state: "open"\|"opening"\|"closed"\|"closing", position?: 0–100 }` | `open`, `close`, `stop`, `set_position` (`position`) |
| `lock` | `{ state: "locked"\|"unlocked"\|… }` | `lock`, `unlock` |
| `climate` | `{ hvac_mode, current_temperature?, target_temperature?, … }`, °C | `set_temperature` (`temperature`), `set_hvac_mode` (`hvac_mode`) |
| `media_player` | `{ state: "off"\|"idle"\|"playing"\|"paused"\|"buffering"\|"standby", volume?: 0–100, muted?, title?, artist?, app?, … }` | `turn_on`, `turn_off`, `media_play_pause`, `media_play`, `media_pause`, `volume_set` (`volume` 0–100), `volume_mute` (`mute`) |
| `fan` | `{ on, percentage? }` | `turn_on`, `turn_off`, `toggle`, `set_percentage` (`percentage` 0–100) |
| `scene` | none | `turn_on` |
| `button` | none | `press` |
| `number` | `{ value }` | `set_value` (`value`) |
| `select` | `{ option }` | `select_option` (`option`) |
| `camera` | `{ state }` | use `irori.picture` for its image |
| `weather` | `{ condition, temperature?, humidity?, … }` | none |

Temperatures are °C. Timestamps are RFC 3339 in UTC; show them in the device's local time.

## Making it

1. Ask which screen it is for (a wall tablet, a phone) and what the person wants to see and
   control, only if you cannot tell. Read the home first, so the entity ids are real.
2. Write the folder. Keep the page responsive: it may be shown full-screen on a tablet and in a
   narrow phone screen.
   Anything a press or a hold opens, such as a brightness slider or a menu, opens over the
   page where it is seen (`position: fixed`, for example as a sheet at the bottom of the screen),
   never below the last card, where a phone shows nothing. A hold needs `user-select: none`
   and `-webkit-touch-callout: none` on the button, or the phone selects its text instead.
3. Inside Irori's assistant, write each file of the page in your answer, in full, between a line
   ```` ```file:<path> ```` and a line ```` ``` ````, then call `propose_dashboard` with the id
   and `dashboard`, without `files`. The person sees the page appear as you write it, so write
   `index.html` first, with the `<style>` block at the top and every card, button and label in
   the HTML, and leave the script for last, only to fill in values and handle presses. It opens
   on the person's screen as a draft, and they save it. To change it, write it again.
4. Outside Irori, with a shell on the Irori machine: `irori dashboards push ./living_room`. Each
   save or push is kept as a version, and a version can be restored.

The dashboard is then at `/d/living_room` in Irori, and at `/d/living_room?kiosk` full-screen.
