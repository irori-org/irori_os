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
bridge = 1
theme = "dark"                 # "auto" (follow the device), "dark" or "light"
entities = ["sensor.living_room_*", "binary_sensor.living_room_*"]   # may read
control = ["light.living_room_*", "media_player.tv"]               # may command, and read
people = []                    # ids of regular users who may open it; the owner always may
```

A pattern is `*` (everything), an entity id, or the start of one followed by `*`
(`light.*`, `light.living_room_*`). Name only what the page needs.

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

irori.on("state", ({ entity_id, state }) => { /* redraw that entity */ });
irori.on("changed", async () => { home = await irori.home(); /* redraw everything */ });
irori.on("theme", (theme) => { /* theme.dark changed */ });

await irori.command("light.living_room_lamp", "turn_on", { brightness: 128 });
await irori.command("light.living_room_lamp", "toggle");
const day = await irori.history("sensor.living_room_temperature");   // last day, oldest first
const src = await irori.picture("camera.front_door");                // a data: URL for <img>
```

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

A state: `{ entity_id, availability: "available" | "unavailable", state, last_changed, … }`.
`state` is `null` when unknown, else tagged by kind:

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
   control. Read the home first if you can (`irori devices --json` on the Irori machine), so the
   entity ids are real.
2. Write the folder. Keep the page responsive: it may be shown full-screen on a tablet and in a
   narrow phone screen.
3. Send it: `irori dashboards push ./living_room`. It is then at `/d/living_room` in Irori, and
   at `/d/living_room?kiosk` full-screen.
4. To change it, edit the files and push again. Each push is kept as a version, and a version can
   be restored.
