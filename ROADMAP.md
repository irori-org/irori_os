# Irori — Roadmap

What's built and what isn't. Rows aren't in order: anything can be picked up once its dependencies are ✅.

**Status:** ✅ done · 🟠 in progress / partial · - not started

**Milestones:** a row that links a [milestone](https://github.com/nicosandller/irori_os/milestones) has open work tracked there: its issues and pull requests, and how many are done.

Vision: [INSPIRATION.md](INSPIRATION.md).

## Core

| ID | Feature | Description | Status | Depends on |
|----|---------|-------------|:------:|------------|
| C1 | Workspace & toolchain | Cargo workspace, CI, lints, xtask | ✅ | |
| C2 | Entity & registry spec | Entities, devices, areas, kinds (`docs/specs/entities.md`) | ✅ | |
| C3 | Extension spec | Manifest + protocol contract (`docs/specs/extensions.md`) | ✅ | |
| C4 | Config dir | `irori.toml`, per-extension config, hot reload (`docs/specs/config.md`) | ✅ | |
| C5 | Registry, state & event bus | In-memory registry/state, typed events, service calls with contexts | ✅ | C2 |
| C6 | Extension host | Load, supervise and restart extensions, crash isolation. Hardening found since: [milestone](https://github.com/nicosandller/irori_os/milestone/2) | ✅ | C3, C5 |
| C7 | Extension install/uninstall | Official packages from `official.toml`, install by URL, separate release packages, update an installed one in place | ✅ | C6 |
| C8 | Install & packaging | `install.sh`, release packaging, port fallback | ✅ | C1 |
| C9 | Rules spec & validation | Rule format, CEL, 3-layer validation as a library | ✅ | C2 |
| C10 | Core log window | In-memory log of the core and each extension, shown in Settings | ✅ | C6 |
| C11 | UI: Devices | Devices and entities as compact tables by area/floor, live state, a control per kind, add-device flow, removing a device unpairs it | ✅ | C5 |
| C12 | UI: Start & Settings | Start screen, Settings, restart button, motion with a switch to turn it off (`docs/motion_design.md`) | ✅ | C11 |
| C13 | UI: Extensions page | Browse, install, uninstall official extensions | ✅ | C7 |
| C14 | UI: First-run setup | A welcome that asks who you are and where the home is; a first run works without it (`docs/specs/config.md` §2), so it is a prompt, not a gate. Users in Settings: owner or user, each with a password, and a sign-in that never lists who lives here (`users.toml`); https with `--tls`. Location and time zone on a map (`home.toml`), which is what arms `time` and `sun` triggers in Automations | ✅ | |
| C16 | API spec & auth | Public API protocol, tokens and scopes for programs that aren't the page (`docs/specs/api.md`). The page's own sign-in is C14 | ✅ | |
| C17 | Public API | HTTP at `/api/…`, scoped tokens, `/api/ws` push, inbound extensions on `/api/extension` | ✅ | C16 |
| C18 | Recorder | Entity history in `irori.db` that survives a restart. The page shows the last day; the file keeps detailed history for `[recorder] retain_days` (default 10) and hourly summaries afterwards. Both are set from the History row in Settings. Home Assistant's hourly statistics from before Irori can be imported for the sensors the owner chooses | ✅ | C5 |
| C21 | UI: Entity history | Last-24h list, chart and state timeline per entity, read from the recorder | ✅ | C18 |
| C22 | CLI command tree | Full UI parity (`devices`, `rules`, `extensions`, `token`…) with `--json`, plus `irori uninstall` for what `install.sh` put down (`docs/specs/cli.md`). Drawing, the map search, and the flow canvas stay on the page | ✅ | C17 |
| C23 | Updates | The `update` kind: firmware for Zigbee, ESPHome and MQTT devices, and Irori's own extensions, in one list on the Devices page. Install asks first, a version can be skipped, installs on one protocol go one at a time, and a failed one says why. Irori says when a newer release of itself is out (`[updates] check`), and one installed with `install.sh` replaces itself: checksum checked, the new binary tried first, the old one kept beside it | ✅ | C5, C32 |
| C24 | Performance budgets in CI | Binary size, RSS, latency, throughput checks (only UI bundle size is enforced today: under 5 MB brotli) | 🟠 | C1 |
| C25 | JSON Schemas & golden examples | Schemas generated from `irori-types`, checked fresh in CI, valid/invalid example tests (`fixtures/`) | ✅ | C2, C3, C4, C9 |
| C26 | Extension signing & permissions | Signature verification, approve permissions on install/update. Only the "full access" approval exists; no signing. [Milestone](https://github.com/nicosandller/irori_os/milestone/5) | 🟠 | C7 |
| C28 | Multi-user | Per-area permissions, an audit log, a regular user's own Automations view. Owner and user roles are C14. A person has the rooms the owner gives them and, outside them, nothing in the home exists for them, on every surface (`docs/specs/access.md`); every change and every refusal is written to a log only an owner reads, which a backup holds as its own part; a regular user writes their own flows, checked against their rooms when saved and whenever the home changes. Follow-ups: rooms on tokens, a view-only role, guests who expire | ✅ | C17 |
| C29 | Backup & restore | One-file backups of the config and the database, taken while running, sealed with a recovery key, on a schedule or before an update, copied to folders (mounted shares, USB), WebDAV and S3. Restore from the page, the terminal, or the first-run welcome, with parts chosen (history can be left as it is); a backup can be checked without restoring it (`docs/specs/backup.md`) | ✅ | C18 |
| C30 | Engine API for extensions | Engines subscribe to state and registry, read history, call services as `Origin::Automation`; API scopes enforced (`docs/specs/automations.md` §B2) | ✅ | C6 |
| C31 | App pages in the sidebar | Extensions add a sidebar page: static bundle, sandboxed frame, bridge, engine RPC (`docs/specs/automations.md` §B3–B4) | ✅ | C6, C12 |
| C32 | Entity kinds | Every Home Assistant device kind: 36 in (covers, locks, fans, climate, media players, updates, alarm panels, dates and times, vacuums, mowers, scenes, trackers, timers, schedules, cameras, and, for the Home Assistant extension, images, notify targets, remotes, weather, calendars and to-do lists), `entity_format` so older engines keep working, unsupported parts of a device listed instead of dropped. Automations read a kind's other values by name (a blind's position), and temperatures are °C throughout. Home Assistant's voice pipeline has no kind: it isn't something in the home | ✅ | C2 |
| C33 | Helpers | Values Irori keeps itself, built into the core (`extensions/helpers.toml`): toggles, numbers, counters, choices, texts, buttons, dates and times, timers and schedules, and values worked out from other entities (groups, thresholds, trends, meters, integrals, derivatives, statistics, history). Each is an ordinary entity, made from the Helpers tab, the CLI or the file. Any number can be counted up and down. Built-ins read the home in-process within their API scopes | ✅ | C5 |
| C34 | Irori as a device | The machine Irori runs on is a device in its own home, with CPU, memory and disk meters | ✅ | C5 |
| C35 | Dev container & device lab | `dev/pi`: a Raspberry Pi-like container to try a PR; `dev/lab`: emulated ESPHome, Zigbee and Matter devices | ✅ | C8 |
| C36 | Web page on a phone | Every page laid out for a phone's browser, and a manifest and icons to add Irori to a home screen. Still to do: a certificate a phone trusts, which Android needs to open it full screen ([milestone](https://github.com/nicosandller/irori_os/milestone/10)) | 🟠 | C11, C12 |

## Extensions

| ID | Feature | Description | Status | Depends on |
|----|---------|-------------|:------:|------------|
| X1 | Demo | A demo house living a day every minute, room by room: doors, presence, vibration, leak and smoke sensors, a garage door, a smart lock, a video doorbell, lights, a TV, metered plugs, cameras, climate and soil sensors, a thermostat and a water boiler | ✅ | C6 |
| X2 | ESPHome | Native API, discovery, plaintext and encrypted | ✅ | C6 |
| X3 | HA Discovery library | `irori-ha-discovery`: HA MQTT Discovery parsing, shared by MQTT and Zigbee | ✅ | C2 |
| X4 | Zigbee | Self-installed Zigbee2MQTT, embedded broker, permit-join | ✅ | C6, X3 |
| X5 | MQTT | Generic MQTT + HA Discovery against an external broker | ✅ | C6, X3 |
| X6 | Floorplan | Walls, floors, rooms, drag devices into rooms, device glyphs, doors and windows that follow their contact sensor, snapping to midpoints and guides, angles, room colours, the plan as JSON, and an assistant that answers about a floor and draws on the plan being edited. Built into the UI. Still open: create/delete areas from the plan, a wall's length typed, per-device icon and label (#27) | 🟠 | C11 |
| X7 | Shadow mode | Run alongside HA on the same devices to validate Irori. It runs beside Home Assistant on the same devices, and what doing so turned up is fixed: devices back at once after a restart, waiting automations carried across one, a device its extension drops kept rather than erased, dropped history and events shown, a hung extension restarted. Still open: the run itself until the two agree (#75), Matter on real devices (#130), and the ping's real bound (#172). [Milestone](https://github.com/nicosandller/irori_os/milestone/1) | 🟠 | X5 |
| X8 | Extension SDKs & templates | `cargo generate` templates, Python package, docs. [Milestone](https://github.com/nicosandller/irori_os/milestone/5) | - | C17 |
| X9 | App contributions | Pages under `/apps/<id>/` beyond the sidebar slot that C31 delivered (config editor, log viewer, terminal) | - | C17, C26, C31 |
| X10 | AI providers | `irori-assist`: Anthropic, OpenAI-compatible, and a local Ollama that Irori installs and manages. Settings, chats for the home, a device, an automation and Settings, and read-only tools are in, plus `propose_helper` and `propose_flow`, which fill a copy the person has open and do not write until Create or Save. No service calls | 🟠 | |
| X11 | AI rule authoring | Natural language → validated flow; "why did/didn't this fire?". Explaining a run is in. Authoring is in for the automation open in the editor, saved or new, with any model: the suggestion lands on the canvas, unsaved, and can be backtested | 🟠 | X10, X19 |
| X12 | Dashboards | Web pages laid out however their author wants, written by AI, that reach the home only through `irori.js` and the entities their `dashboard.toml` names (`docs/specs/dashboards.md`, #154). Kept in the config directory with versions; shown at `/d/<id>`, full-screen for a wall tablet; pushed from the command line. Still open: dashboards and cards shipped by extensions, live camera video, a ready-made dashboard | 🟠 | C17, C31 |
| X13 | AI dashboards | Any AI writes a dashboard from the author's guide Irori serves (`/irori/v1/guide.md`), and the assistant inside Irori writes drafts the owner saves | 🟠 | X10, X12 |
| X14 | HA backend adapter | Visualizer and AI features against an existing HA instance. The Home Assistant extension brings Home Assistant's devices, entities, rooms, floors and history into Irori while Home Assistant keeps running them, passes commands on (or reads only), and hands a device over to Irori's own extension and back. Irori installs beside Home Assistant on one machine, or as its app. A flow that acts on a device a Home Assistant automation also acts on gets a warning that names the automation. [Milestone](https://github.com/nicosandller/irori_os/milestone/11) | 🟠 | X19 |
| X15 | HA automation importer | HA YAML → Irori flows, with a report of what didn't convert. One automation at a time is brought over from Home Assistant as a switched-off flow, or refused whole with the reasons; turning the flow on switches the Home Assistant one off. Still open: templates, choose/if, repeat, wait-for-trigger, variables, scripts, and automations with no `id` (#149) | 🟠 | X19 |
| X16 | Z-Wave | Via `zwave-js-server` | - | C17 |
| X17 | Matter | Via the Open Home Foundation Matter Server (matter.js), installed and run the way Zigbee runs Zigbee2MQTT (#82). Adds a device from its pairing code, over the network or Bluetooth (handing it the Wi-Fi or Thread network), or one shared from Google Home, Apple Home or Home Assistant. Lights, plugs, switches, locks, covers, thermostats, fans, sensors and bridged devices, read and commanded; firmware updates as the `update` kind. Buttons as `event` entities, each press reported as it happens. Tried on emulated devices; real devices and Bluetooth hardware next. Valves and smoke alarms not yet. `rs-matter` stays open for a single binary later | 🟠 | C6 |
| X18 | Vendor cloud connector | `irori-cloud` for cloud vendors, and SwitchBot first: devices read and commanded through SwitchBot's cloud within its daily call limit (shared with Home Assistant), and read over Bluetooth nearby with no account, which spares those calls. The network map shows a vendor's cloud. Still open: commands over Bluetooth, SwitchBot's webhook, infrared remotes, then Tesla | 🟠 | C6 |
| X19 | Automations (flows) | Freeform flow engine + canvas editor: live validation, traces on the canvas, near-misses, live runs, test and dry runs, 24h backtest, versions, every entity kind (`docs/specs/flows.md`). Time and sun triggers are in (armed from the home's time zone and location). Still open: a lock or alarm code comes from `secrets.toml` and never sits in the flow file or a trace | 🟠 | C9, C30, C31 |
| X20 | Google Cast | Chromecasts, speakers and speaker groups on the local network, as media players | ✅ | C6, C32 |
| X21 | ONVIF cameras | IP cameras over ONVIF and RTSP, found by WS-Discovery or listed by address: live video and sound, a picture, motion and other detections as sensors, turning, zoom and presets, hold to talk, and a Reolink's spotlight, siren and lights through its own API. Tapo cameras not yet confirmed (#243) | ✅ | C6, C32 |
| X22 | TP-Link | Tapo plugs and power strips, and Kasa firmware on the same local API, read and switched on the local network with no cloud. Reading is checked against real plugs and strips; switching isn't yet (#141). The older Kasa protocol, bulbs, hubs and cameras are left out | 🟠 | C6 |
| X23 | AirGradient | Air monitors read over each monitor's own local API, with no cloud. Still open: changing a monitor's settings (#214), and finding monitors without listing their addresses (#215) | 🟠 | C6 |
| X24 | Bambu Lab | One printer read over its own MQTT, with no cloud or Bambu account: what it's doing, progress, temperatures and filament slots. Not yet tried on a real printer. Still open: pause, resume and stop, more readings, more than one printer and finding them (#173) | 🟠 | C6 |
| X25 | ECHONET Lite | Electric water heaters (EcoCute), solar inverters and distribution-board meters, found without an account over UDP, with the water heater's settings. Other Sets and the board's channels are left out | ✅ | C6 |
| X26 | Outside data | The weather now, and today's and tomorrow's rain, high and low at the home, from MET Norway; expected solar energy for today and tomorrow from Forecast.Solar. Neither needs an account, and each is its own extension. Not yet tried against the real services. Still open: the grid's carbon intensity, which needs a key (Electricity Maps), and a key of one's own for Forecast.Solar (#142) | 🟠 | C6, C14, C32 |
