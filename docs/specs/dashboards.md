# Spec: dashboards

A dashboard is a web page that shows and controls part of the home, laid out however its author
wants. Irori sets no card types, grid or layout rules. What limits a dashboard is what it can
reach: one script, `irori.js`, and only the entities its file names.

Dashboards are meant to be written by AI, inside Irori or outside it. The format is small and
stable so that what an AI writes today still works after an update.

Design discussion: issue #154. Roadmap rows X12 and X13.

## 1. Why this shape

| Problem with card-and-grid dashboards | What a dashboard does instead |
|---|---|
| The layout is limited to what the cards and grids allow | No layout rules. A page can draw anything |
| Custom cards break after updates because they use the host's internal frontend code | A page can use only `irori.js`. Its contract is versioned (`bridge = 1`), and every published version keeps working. A breaking change is a new version beside the old one |
| Colours switch between dark and light depending on the device, and cards follow the theme only partly | The dashboard chooses its theme (§2). Irori sends the colour values for that theme, whatever the device prefers |
| Stale cached files after an update | Dashboard files and `irori.js` are sent with `Cache-Control: no-cache` |
| Custom code runs inside the host with full access | The page runs in a sandboxed frame. It has no cookie, no API access and no internet. It reaches only what the shell hands it |

Tenet 5 of INSPIRATION.md ("structured over textual") applies to what a dashboard may touch,
which is declared and checked. It does not apply to how a dashboard looks.

## 2. Files

A dashboard is a folder in the config directory:

```
$CONFIG/dashboards/<id>/
  dashboard.toml
  index.html
  … any other files the page loads (scripts, styles, images)
```

`<id>`: 1–64 characters of lowercase letters, digits and `_`, with `_` only between words (`living_room`), like every other id in Irori.

Files are text (UTF-8). A picture goes in as SVG or as a `data:` URL. Paths follow the package
path rules of [extensions.md](extensions.md) §3: no `..`, no hidden names. A dashboard holds at
most 64 files and 1.5 MB in all.

`dashboard.toml`:

```toml
name = "Living room"
description = "The wall tablet by the sofa: lights, climate and the front door camera."
bridge = 1
theme = "dark"
entities = ["light.living_room_*", "sensor.living_room_*", "camera.front_door"]
control = ["light.living_room_*", "media_player.tv"]
people = ["01JABCDEFGHJKMNPQRSTVWXYZ0"]
```

| Field | Type | Default | Meaning |
|---|---|---|---|
| `name` | text, 1–80 characters | required | Shown in the list and the page title |
| `description` | text, up to 200 characters | `""` | One sentence under the name in the list: which screen it is for and what it shows |
| `bridge` | integer | required | The `irori.js` contract the page was written for. Only `1` exists |
| `theme` | `"auto"`, `"dark"` or `"light"` | `"auto"` | `auto` follows the device. The other two are fixed |
| `entities` | list of patterns | `[]` | Entities the page may read |
| `control` | list of patterns | `[]` | Entities the page may send commands to. An entity the page may control may also be read |
| `people` | list of user ids | `[]` | Regular users who may open the dashboard. The owner always may |

A **pattern** is one of:

- `*`: every entity;
- an entity id ending in `*`: every entity whose id starts with the part before it
  (`light.*`, `light.living_room_*`);
- an entity id: that entity.

Nothing else is a pattern. A list with anything else in it is refused when the dashboard is
saved.

## 3. Who may see a dashboard

- An owner sees every dashboard.
- A regular user sees a dashboard only when their id is in its `people`.
- Inside a dashboard, a regular user still has only their own rooms ([access.md](access.md)):
  the shell hands the page only what that person may see, and a command is sent as that person.
  A dashboard never gives anyone more than they already have.
- A token sees every dashboard, as it sees the whole home.

## 4. The API

| Request | Needs | Answer |
|---|---|---|
| `GET /api/dashboards` | use | The dashboards this person may open (§3): `[{ id, name, description?, theme, bridge, entities, control, people, version, src, draft? }]`. `people` is empty for anyone but an owner. `src` is where the shell frames the page. For an owner, `draft` is the number of the assistant's waiting draft (§8a), and a draft of a dashboard that was never saved is listed too, with `version` 0 and its draft's `src` |
| `GET /api/dashboards/<id>` | run | `{ id, dashboard, files, version }`: `dashboard` is `dashboard.toml` as JSON, `files` maps each path to its text |
| `PUT /api/dashboards/<id>` | run | Body `{ dashboard, files }`, both as above. Replaces the whole dashboard. Answers `{ version, warnings }`. `warnings` names patterns that match no entity now. A save that changes nothing keeps the same version |
| `DELETE /api/dashboards/<id>` | run | Removes the dashboard and its versions |
| `GET /api/dashboards/<id>/versions` | run | `[{ version, saved_at, by? }]`, newest first |
| `POST /api/dashboards/<id>/versions/<version>/restore` | run | Saves that version again as a new version. Answers `{ version }` |
| `GET /api/dashboards/<id>/draft` | run | The assistant's draft (§8a): `{ n, dashboard, files, src }`. `src` is `/drafts/<key>/`, served like `/boards/<key>/` |
| `DELETE /api/dashboards/<id>/draft` | run | Throws the draft away. The saved dashboard stays. 204 |

Saving, deleting and restoring are written to the activity log as `dashboard_saved`,
`dashboard_deleted` and `dashboard_restored`.

**Versions.** Each save that changes something keeps a copy, numbered from 1, in
`$CONFIG/dashboards/.versions/<id>/<version>.json`, with when it was saved and who saved it.
The newest 50 are kept. Backups hold them with the rest of the config directory.

**Serving the page.** The shell frames the page at `src`, which is
`/boards/<key>/` with `<key>` a random value Irori makes for each dashboard when it starts. The
files are served there with the same rules as extension pages
([automations.md](automations.md) §B3): the same Content-Security-Policy, including
`sandbox allow-scripts`; `Access-Control-Allow-Origin: *` on these files only; a 403 when a
browser opens one as a page of its own; and `Cache-Control: no-cache`. Like extension pages they
are served without a sign-in, because the sandboxed frame sends no cookie. The key keeps them
from being read by anyone who has not been given the dashboard. A key changes when Irori
restarts.

## 5. `irori.js`

Irori serves the script at `/irori/v1/irori.js`, with its type definitions at
`/irori/v1/irori.d.ts` and a guide for authors, written for AI models, at `/irori/v1/guide.md`.
The Content-Security-Policy forbids scripts written inline in the HTML, so the page's code
goes in a file beside it:

```html
<!-- index.html -->
<script type="module" src="app.js"></script>
```

```js
// app.js
import { irori } from "/irori/v1/irori.js";
```

The script is a thin wrapper over the bridge (§6). It sets `color-scheme` on the page to the
dashboard's theme, so form controls and scroll bars match.

```ts
const hello = await irori.ready();          // { bridge, dashboard: { id, name }, theme, can }
const home = await irori.home();            // { entities, devices, areas, states }
irori.on("state", ({ entity_id, state }) => …);
irori.on("changed", () => …);               // devices or entities changed: read home() again
irori.on("theme", (theme) => …);
await irori.command("light.living_room_lamp", "turn_on", { brightness: 128 });
await irori.history("sensor.living_room_temperature");          // the last day
await irori.summary("sensor.living_room_temperature", since);   // hourly
await irori.picture("camera.front_door");   // a data: URL
irori.log("something went wrong");
```

## 6. The bridge, version 1

Messages are JSON strings passed with `postMessage`, the same envelope as extension pages
([automations.md](automations.md) §B4): page → shell `{ irori: 1, id, op, args }`; shell → page
`{ irori: 1, id, value }` or `{ irori: 1, id, error }`, and events `{ irori: 1, event, value }`.

The shell checks every message against the dashboard's lists as the server gave them. It never
takes the lists from the page. A page that skips `irori.js` and posts messages itself gets the
same answers.

| `op` | Checked against | Does |
|---|---|---|
| `hello` | — | `{ bridge: 1, dashboard: { id, name }, theme, can: { entities, control } }` |
| `home` | `entities` + `control` | `{ entities, devices, areas, states }`: only the entities the page may read, the devices they belong to, and the areas those are in |
| `command` `{ entity_id, command, data? }` | `control` | Sends the command as the person looking at the page (`POST /api/command`). `null`, or an error |
| `history` `{ entity_id }` | `entities` + `control` | The last day's states of one entity, oldest first |
| `summary` `{ entity_id, since }` | `entities` + `control` | Hourly summaries since `since` (RFC 3339) |
| `picture` `{ entity_id }` | `entities` + `control` | A camera's current picture, as a `data:` URL |
| `log` `"…"` | — | Writes a line to the shell's console. No answer |

| `event` | When |
|---|---|
| `state` `{ entity_id, state }` | An entity the page may read changed state |
| `changed` | Entities, devices or areas changed. Read `home` again |
| `theme` `{ dark, reduced_motion, tokens }` | The theme changed |

`theme.tokens` are the shell's CSS custom properties (`--bg`, `--fg`, `--card`, `--ember`, …)
with the values for the dashboard's theme, not for the theme the device prefers.

## 7. The shell

- **Dashboards** in the sidebar lists the dashboards this person may open.
- `/d/<id>` shows one beside the sidebar.
- `/d/<id>?kiosk` shows it on its own, with no sidebar, for a wall tablet or a phone's home
  screen.
- `?theme=dark` or `?theme=light` on either address overrides the dashboard's theme for that
  screen.

## 8. The command line

`irori dashboards list`, `irori dashboards push <dir> [--id <id>]` (the folder holds
`dashboard.toml` and the page; the id defaults to the folder's name), `irori dashboards pull <id>
<dir>`, `irori dashboards versions <id>`, `irori dashboards restore <id> <version>`, `irori
dashboards remove <id>`, and `irori dashboards guide`, which prints the author's guide. `guide`
needs no sign-in and `list` needs any. The others need an owner signed in with `irori login`.

## 8a. The assistant

This is how a dashboard is normally made. With a cloud model set up, an owner asks the assistant
to write one: **New dashboard** on the Dashboards page starts a new one, and **Ask** on a
dashboard changes it. The model is given the
author's guide, the home's entities by room (those a device keeps for diagnosis or setup left
out), and the tools `read_dashboard` and `propose_dashboard`, with four rounds of tools so a
refused proposal can be put right. `get_device` finds a device by its name or by one of its
entity ids. A proposal is checked like
a save, then kept as the dashboard's draft in the data directory, `dashboard-drafts/<id>/`. Only
the latest draft is kept, and it is not backed up. The shell opens it at `/d/<id>?draft=<n>`,
with **Save** and **Discard** above it, and the Dashboards page lists it until it is saved or
discarded, so a draft of a new dashboard is not lost when its chat is closed. Save sends it
through `PUT /api/dashboards/<id>`, so it is checked again, kept as a version and logged. Saving
drops the draft; Discard deletes it. A model on this machine
has no tools: it explains and points to the guide.

## 9. Not in this version

| Topic | Notes |
|---|---|
| A drag-and-drop editor | AI writes and edits dashboards |
| Live camera video | Stills only, through `picture` |
| Cards from extensions, `contributes.dashboard` and `contributes.card` | Both stay reserved in the manifest. Extensions shipping dashboards come later |
| Internet access from a page | Fonts, scripts and pictures ship inside the dashboard |
| Energy | Issue #155 |
| A ready-made dashboard | A later official extension |
| A sign-in that renews while a wall tablet uses it | A sign-in lasts 30 days today |
