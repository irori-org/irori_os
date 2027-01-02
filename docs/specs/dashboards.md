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
icon = "M3 10l9-7 9 7v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z"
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
| `icon` | SVG path data, up to 2,000 characters | `""` | The glyph beside the name in the sidebar: a line drawing in a 24 by 24 box, drawn with the shell's stroke. Only digits, spaces and path commands; none means Irori's dashboard glyph |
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
| `POST /api/dashboards` | run | Starts a new, empty dashboard for the assistant to write (§8a): a random id of ten letters and digits, so no id is handed out twice, with a blank draft numbered 0 and an empty chat, so it has a tab before anything is in it. 201 `{ id }` |
| `GET /api/dashboards` | use | The dashboards this person may open (§3): `[{ id, name, description?, icon?, theme, bridge, entities, control, people, version, src, draft?, extension?, settings? }]`. The last two are for a dashboard from an extension (§10). `people` is empty for anyone but an owner. `src` is where the shell frames the page. For an owner, `draft` is the number of the assistant's waiting draft (§8a), and a draft of a dashboard that was never saved is listed too, with `version` 0 and its draft's `src` |
| `GET /api/dashboards/<id>` | run | `{ id, dashboard, files, version }`: `dashboard` is `dashboard.toml` as JSON, `files` maps each path to its text |
| `PUT /api/dashboards/<id>` | run | Body `{ dashboard, files }`, both as above. Replaces the whole dashboard. Answers `{ version, warnings }`. `warnings` names patterns that match no entity now. A save that changes nothing keeps the same version |
| `PATCH /api/dashboards/<id>` | run | Body `{ name?, icon? }`: a new name or icon by hand. The saved dashboard takes it as a new version, and a draft waiting to be saved takes it too, keeping its number. Answers `{ version? }` |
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
await irori.ask();                          // open the assistant to change this dashboard
const home = await irori.home();            // { entities, devices, areas, states }
irori.on("state", ({ entity_id, state }) => …);  // `state`: the whole record, as in home().states
irori.on("changed", () => …);               // devices or entities changed: read home() again
irori.on("theme", (theme) => …);
await irori.command("light.living_room_lamp", "turn_on", { brightness: 128 });
await irori.history("sensor.living_room_temperature");          // the last day
await irori.summary("sensor.living_room_temperature", since);   // hourly
await irori.totals(["sensor.solar", "sensor.grid"], { since, until, per: "day" });  // counters
await irori.settings();                     // for a dashboard from an extension (§10)
await irori.picture("camera.front_door");   // a data: URL
irori.log("something went wrong");
```

`irori.js` hides every element with the attribute `data-irori-ask` unless `hello.can.ask` is
true, and a press on one calls `irori.ask()`. This is the dashboard's own button to change it
(§8a).

## 6. The bridge, version 1

Messages are JSON strings passed with `postMessage`, the same envelope as extension pages
([automations.md](automations.md) §B4): page → shell `{ irori: 1, id, op, args }`; shell → page
`{ irori: 1, id, value }` or `{ irori: 1, id, error }`, and events `{ irori: 1, event, value }`.

The shell checks every message against the dashboard's lists as the server gave them. It never
takes the lists from the page. A page that skips `irori.js` and posts messages itself gets the
same answers.

| `op` | Checked against | Does |
|---|---|---|
| `hello` `{ button? }` | — | `{ bridge: 1, dashboard: { id, name }, theme, can: { entities, control, ask, settings } }`. `button` says whether the page has a `data-irori-ask` button of its own; if not, the shell shows one for an owner. `ask` is true when the person looking may change the dashboard: an owner, and not a dashboard from an extension. `settings` is true when they may change the settings of the extension it comes with |
| `button` `{ button }` | — | The page put up or took down its own `data-irori-ask` button after `hello`; `irori.js` sends it as that happens. `null` |
| `ask` | `can.ask` | Opens the assistant beside the dashboard, or in kiosk opens the dashboard with the assistant. `null`, or an error |
| `home` | `entities` + `control` | `{ entities, devices, areas, states }`: only the entities the page may read, the devices they belong to, and the areas those are in |
| `command` `{ entity_id, command, data? }` | `control` | Sends the command as the person looking at the page (`POST /api/command`). `null`, or an error |
| `history` `{ entity_id }` | `entities` + `control` | The last day's states of one entity, oldest first |
| `summary` `{ entity_id, since }` | `entities` + `control` | Hourly summaries since `since` (RFC 3339) |
| `totals` `{ entity_ids, since, until, per }` | `entities` + `control`, for each of them | How much several counters went up by `hour`, `day` or `month` ([api.md](api.md) §3.2) |
| `settings` | Only for a dashboard from an extension | The extension's settings that its schema gives to the page (§10) |
| `picture` `{ entity_id }` | `entities` + `control` | A camera's current picture, as a `data:` URL |
| `log` `"…"` | — | Writes a line to the shell's console. No answer |

| `event` | When |
|---|---|
| `state` `{ entity_id, state }` | An entity the page may read changed state. `state` is its whole state record, the same as its item in `home`'s `states` |
| `changed` | Entities, devices or areas changed. Read `home` again |
| `theme` `{ dark, reduced_motion, tokens }` | The theme changed |

`theme.tokens` are the shell's CSS custom properties (`--bg`, `--fg`, `--card`, `--ember`, …)
with the values for the dashboard's theme, not for the theme the device prefers.

## 7. The shell

- Each dashboard this person may open is a tab at the top of the sidebar, with its icon and name.
- **Create dashboard**, at the top right of the assistant page, for owners, starts a new one
  (§8a) and opens its tab.
- `/d/<id>` shows one beside the sidebar, with nothing above it but the draft's **Save** and
  **Discard**. For an owner, the dashboard's chat opens on the right, from the page's own ask
  button. Its head has the dashboard's icon and name, **Details** (who may see it, its
  versions), **Edit**, which renames the dashboard or changes its glyph from a set of line
  drawings, and **HTML**, which copies the page as one HTML file, its own style sheets and
  scripts written into it.
- A dashboard that is gone, deleted here or anywhere else, opens the assistant's page instead.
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

This is how a dashboard is normally made. With a model set up, on this machine or in the
cloud, an owner asks the assistant
to write one: **Create dashboard** starts a new one (`POST /api/dashboards`) and opens its tab,
with the dashboard's chat and example requests where the assistant's own chat was, so nothing
moves but what is written in it. After the first request the chat
moves to the right and the page is built beside it. **Ask**, or the dashboard's own
`data-irori-ask` button, opens the chat again to change it. Each dashboard has its own chat,
and remembers in the browser whether it was open. When an answer ends, the page reads the
dashboard again, so a draft written while the person was on another page is shown on return.
While an answer is being written, and until the draft it ends with has loaded, Save and
Discard are disabled, so Save always sends the draft on screen. A draft never changes who may
open a dashboard: `propose_dashboard` gives it the saved dashboard's `people` (none for one
never saved), and Save sends the `people` saved at that moment, whatever the draft holds.

The model is given the author's guide, the home's entities by room (those a device keeps for
diagnosis or setup left out), the dashboard as it is now (its draft if there is one, otherwise
the saved one; nothing for a new one), and the tools `read_dashboard` and `propose_dashboard`,
with six rounds of tools (four elsewhere) so a refused proposal can be put right. An answer that stops after a refused proposal is pressed once, in the same answer, to write the page and propose it. An answer that ends without a draft after a refused proposal says so, with the reason. It writes each of the page's
files in its answer, between a line `` ```file:<path> `` and a line `` ``` ``, then calls
`propose_dashboard` with the id and `dashboard` only. A `dashboard.toml` written as a file is
taken as `dashboard`. With xAI, the request asks for `reasoning_effort: "low"`: at its usual
effort Grok 4.7 thought for eight minutes before writing a page it then wrote in half a minute,
and at low effort it starts within seconds. A model that refuses the setting is asked again
without it. The server takes the files out of the
answer, so they are not shown as chat, and streams what has been written so far to the page as
`building` events, `{ files: [[path, text, finished]], bytes }`, at most every 0.25 seconds. The
shell draws them in a sandboxed frame with no scripts and no network, changed in place: what is
already drawn stays, and what is new fades in, so the page unrolls while it is written. The real
draft replaces it when the proposal is accepted. Files written this way
are put into a `propose_dashboard` call that has none, and a later call in the same answer
that has none gets the last files written, so a refused proposal is put right without writing
the page again. A call's `dashboard` may be a JSON object, its text, or dashboard.toml's own
text; one that is none of these is refused with the reason. In a dashboard's own chat the
dashboard's id is used, whatever id the call gives. Files written with no call after them are proposed anyway, with the
dashboard's `dashboard.toml` as it is; a new dashboard has none, so the model is asked for it.
The dashboard as it is now goes into the prompt only up to 60,000 characters of files; past
that the model reads it with `read_dashboard`. A proposal is refused if a new
dashboard keeps the name "Dashboard", if it has no `icon`, or if no file has a `data-irori-ask`
button or calls `irori.ask()`; the model gives the dashboard a name and icon of its own the
first time, and keeps them on later changes unless asked. `get_device` finds a device by its name or by one of its
entity ids. A proposal is checked like
a save, then kept as the dashboard's draft in the data directory, `dashboard-drafts/<id>/`. Only
the latest draft is kept, and it is not backed up. The shell opens it at `/d/<id>?draft=<n>`,
with **Save** and **Discard** above it, and the Dashboards page lists it until it is saved or
discarded, so a draft of a new dashboard is not lost when its chat is closed. An owner sees the
waiting draft at `/d/<id>` too, however the page is reached (the sidebar, a reload); a kiosk
shows what is saved. The answer runs on in Irori when the page is left, and a draft of another
dashboard than the one on show does not take the screen. Save sends it
through `PUT /api/dashboards/<id>`, so it is checked again, kept as a version and logged. Saving
drops the draft; Discard deletes it.

## 9. Not in this version

| Topic | Notes |
|---|---|
| A drag-and-drop editor | AI writes and edits dashboards |
| Live camera video | Stills only, through `picture` |
| Cards from extensions, `contributes.card` | Stays reserved in the manifest |
| Internet access from a page | Fonts, scripts and pictures ship inside the dashboard |
| A sign-in that renews while a wall tablet uses it | A sign-in lasts 30 days today |

## 10. A dashboard from an extension

An extension can bring one dashboard. The energy dashboard ([energy.md](energy.md)) is one.

```toml
[[contributes.dashboard]]
path = "dashboard"      # a folder with dashboard.toml and the page
```

- The folder has the format and the limits of §2. `people` in its `dashboard.toml` is refused: an
  extension doesn't decide who may open it. A package with a dashboard that breaks these rules, or
  whose id a dashboard in the config folder already has, is not installed.
- At most one for each extension. It can come alone, with no program. The extension is then
  `running` while it is turned on.
- It is listed with the other dashboards, under the extension's id. It is read-only: **Ask**,
  **Edit** and versions are not offered, and the requests that change a dashboard answer 409. In
  their place an owner has **Settings**, which opens the extension's settings, and **Details**.
- An update of the extension replaces it. Turning the extension off or uninstalling it removes it.

**Who may open it.** An owner chooses in **Details**, or with `PUT /api/dashboards/<id>/people` and
`{ people }`, a list of the ids of regular users. Irori keeps it in `$CONFIG/dashboards/people.toml`, outside the
package, so an update doesn't lose it. An uninstall removes it.

**What it may read.** The entities its `dashboard.toml` names, and those chosen in settings that
the extension's schema marks with `"x-irori-dashboard": true` and `"format": "entity"`
([extensions.md](extensions.md) §6.3). As everywhere, a regular user has only those in their rooms.

**Its settings.** `irori.settings()` gives the page the settings with that mark. Everyone who may
open the dashboard can read them, so a setting without the mark stays out, and a secret is never
given, marked or not. When the settings change or the extension is updated, `src` changes. An
owner's open page is then loaded again. Another person has the new settings the next time they open
the dashboard.
