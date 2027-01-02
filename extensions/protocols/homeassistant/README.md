# irori-protocol-homeassistant

Try Irori on the home your Home Assistant already runs. This extension brings Home Assistant's
devices, entities, rooms and floors into Irori while Home Assistant keeps running them: it reads
Home Assistant over its WebSocket API and follows its changes. It passes on the commands you give in
Irori **by default**; turn off "Let Irori control devices" for a read-only try. Nothing about your
Home Assistant's setup changes.

> **Use an `https://` address if you can.** Over `http://`, your Home Assistant administrator's
> access token travels unencrypted on your local network, where another device on it could read
> it. The extension's settings page says so next to the address.

## What it does

- **Signs in** to Home Assistant's WebSocket API (`/api/websocket`) with a long-lived access
  token of an administrator, at its `https://` (`wss://`) or `http://` (`ws://`) address. Over
  `https://` the certificate is checked before the token is sent; over `http://` the token
  travels unencrypted on the local network.
- **Reads** the floor, area, device and entity registries and every entity's state, and follows
  them: entities' changes through `subscribe_entities` (only the entities it brought over), and
  the four registries' `*_registry_updated` events. A registry change is read again two seconds
  later, once a burst of them has settled.
- **Brings over devices** keyed by Home Assistant's device id, with their name, maker, model,
  versions and serial number. A device's area becomes its suggested room. Its MAC, Bluetooth and
  Zigbee addresses and its serial number are its `connections`, so a device another extension
  also reaches (an ESPHome board, a Zigbee bulb) is recognised and not listed twice.
- **Brings over entities** keyed by their entity registry entry's id, which stays the same when
  an entity is renamed. Each keeps its name and its entity id after the `.`.
- **Removes what no longer comes over**: removed or disabled in Home Assistant, or left out in
  this extension's settings, also while Irori wasn't running. It keeps the ids it brought over in
  its own store for that. An entity Home Assistant lists but hasn't loaded yet stays.
- **Proposes Home Assistant's floors and rooms**, by name, for the owner to bring over in one
  step under **+ Add device**, best before adding the devices. Devices land in their rooms once
  those exist.
- **Lists what it doesn't bring over** on the extension's page: an entity Irori couldn't take
  (a water heater whose modes Irori's don't include), with the reason, and kinds Irori doesn't
  have (Home Assistant's voice pipeline: `tts`, `stt`, `conversation`…).
- **Shows a camera's picture, or an image's,** when a page asks for it, from Home Assistant's
  camera or image proxy (`/api/camera_proxy/<entity_id>`, `/api/image_proxy/<entity_id>`, over
  plain `http://`, signed in with the same token). Their own access token, in their attributes,
  is never passed on.
- **Streams a camera live** when Home Assistant streams it: `camera/stream` gives an HLS
  playlist of fragmented MP4, the container Irori's live view plays, so its init segment and then
  each new segment are passed on as they are, starting at the newest, until nobody watches.
- **Lends Home Assistant's history** from before Irori recorded an entity, when a page opens its
  history or a flow is backtested (`docs/specs/protocols.md` §5.7): the changes from
  `history/history_during_period` and, for a sensor that measures or counts, the hourly
  statistics from `recorder/statistics_during_period`. One entity per question, one question at
  a time, never on connecting, and only for the stretch before Irori's own record begins. Irori
  shows it with a note saying where it came from, and stores none of it, except the hourly
  statistics you choose to import (below).
- **Passes commands on** as `call_service` to the entity, and answers once Home Assistant has
  carried it out, within 8 seconds. The change it causes is reported as caused by that command.
- **Reconnects on its own** when Home Assistant restarts or the network drops: after a second,
  then doubling to a minute. Meanwhile everything it brought over is unavailable, and commands
  are answered "not connected".

## What comes over

By default, entities that:

- are on a Home Assistant device, are one of Home Assistant's helpers (`input_boolean`,
  `input_number`, `input_select`, `input_text`, `input_button`, `input_datetime`, `timer`,
  `schedule`), or are a weather service, a calendar or a to-do list, which often have no device;
- are of a kind Irori has: `light`, `switch`, `sensor`, `binary_sensor`, `button`, `number`,
  `select`, `cover`, `lock`, `fan`, `event`, `valve`, `siren`, `climate`, `media_player`, `camera`,
  `device_tracker`, `update`, `alarm_control_panel`, `vacuum`, `water_heater`, `humidifier`,
  `lawn_mower`, `scene`, `text`, `date`, `time`, `datetime`, `image`, `notify`, `remote`,
  `weather`, `calendar`, `todo`, `timer` and `schedule`. A helper comes over as the kind it is: an
  `input_boolean` is a switch, an `input_datetime` a date, a time or both. The weather comes in
  Irori's units (°C, hPa, km/h, km) whatever Home Assistant shows it in;
- aren't disabled or hidden;
- aren't part of Home Assistant itself: Core, the Supervisor, the operating system, its apps
  (add-ons), its backups, and the cards, integrations and themes HACS installed, which Home
  Assistant lists as devices. Naming their integration (`hassio`, `backup`, `hacs`) in
  `include_integrations` brings them over.

Like every device, each waits under **+ Add device** until you add it. What Home Assistant has on
no device (a calendar, a to-do list, a helper) is offered there as a device of its own, by its own
name, and can be removed like one. Before version 0.11 these came into the home unasked: the ones
already in your home stay, with their name and history, until you remove them.

The network map draws the devices too: Home Assistant between Irori and its devices, each device hanging
off the one Home Assistant says it's reached through (a Hue bridge, Zigbee2MQTT), over Zigbee,
Bluetooth or the home's network when Home Assistant knows its address there. Online services it
lists as devices (the weather, the sun) are drawn over the internet.

A device's settings and diagnostics (`entity_category`) come over too, marked as such, so a
device has everything it has on Home Assistant's device page.

The settings widen or narrow that:

- `include_integrations` / `include_areas` also bring over everything else of those
  integrations or in those areas: entities on no device and hidden ones. Disabled entities never
  come over.
- `exclude_integrations` / `exclude_areas` leave those out, whatever else says.

Areas are matched by name, integrations by their domain (`hue`, `zha`, `mqtt`…), both ignoring
case.

## Which side runs what

While this extension is installed, Irori's Devices list and a device's page say who runs each
device: **Home Assistant** for what came through here, **Irori** for what one of Irori's own
extensions reaches. Automations says its flows are run by Irori. Without this extension nothing is
labelled: a home with one side has nothing to tell apart.

### A flow and an automation on the same device

While both systems run, one can undo what the other does. When a flow acts on a device that a
Home Assistant automation also acts on, the Automations page warns the home's owner and names the
automation: on the flow in the list, and on the step in the editor. It is only a warning: the flow
runs, and nothing is switched off in Home Assistant.

- It counts what an automation's **actions** control, not what starts it: an entity, or a device,
  area, floor or label (resolved as Home Assistant does, without what the target excludes), and
  what a group or a scene holds, when the action works on that kind: `light.turn_off` on a group
  leaves the group's blinds out. A device named by the id it had before Home Assistant 2026.8
  split it counts as the devices it became. An integration's own action (`lifx.effect_pulse`) on a
  device, area, floor or label counts for that integration's entities there. A flow that controls a group or a scene is warned about an
  automation on something it holds.
  Automations made from a blueprint or written in YAML without an `id` are included.
- Automations that are off in Home Assistant don't count, and neither does the twin of a flow
  brought over. A flow brought over and still off isn't warned about: Home Assistant runs it.
- A device that one of Irori's own extensions reaches counts too, when Irori recognises it as the
  same device. So does a device the automation controls through an entity Irori doesn't have, such
  as a hidden one.
- It is read while the Automations page is open, at most once a minute, so a change in Home
  Assistant can take a minute to show. When Home Assistant doesn't answer about an automation,
  what was last known of it stays.
- **Not seen:** a target worked out by a template, what a script run by the automation
  controls, and what an integration's own action on a device, area, floor or label does to
  another integration's entities.

## Bringing an automation over

On the Automations page, **+ Add from Home Assistant** opens a window listing Home Assistant's
own automations and scripts, each with **Add**, and **Add all**. It's there as soon as this extension is
installed, before any of its devices are added. Adding one makes it an Irori flow, **switched
off**, that remembers which Home Assistant automation it came from (its twin). Home Assistant
keeps running its own, and adding one changes nothing in Home Assistant. If it uses devices this
extension found that aren't in your home yet, Irori names them in its own window first and adds
them only if you say yes. The flows are then listed in two: **Run by Irori** and **Run by Home
Assistant**, each with a button to move them all. When an automation uses something a flow
can't do yet (a template trigger, a call on a whole area…), nothing is brought over and every such part is listed. Only the
home's owner can do this. What translates is in `docs/specs/flows.md` §8.

A script becomes a flow that other flows run, with its fields as inputs. The scripts an automation
runs are added with it. Such a flow is on, but does nothing until another flow runs it; the script
in Home Assistant is not changed, and Home Assistant's own automations go on running it.

This extension answers the Automations extension, and nobody else (its manifest's `answers`). It
reads three things for it: the automations and scripts, from `get_states` and the entity registry;
the setup of one, from Home Assistant's REST API (`GET /api/config/automation/config/<id>` and
`GET /api/config/script/config/<key>`); and what the automations that are on act on, from each
one's setup over the WebSocket (`automation/config`). An automation written in YAML
without an `id` has no setup there to read, and is listed as such.

### Turning the flow on switches its twin off

So the same light isn't switched by both, **turning a brought-over flow on switches off its twin
in Home Assistant**, and only that one automation. Irori asks first: the warning names the
automation, and the flow stays off unless you confirm. If Home Assistant refuses or can't be
reached, the flow stays off too and you're told why.

- **Turning the flow off, deleting it, or removing this extension switches the twin back on.**
  In the **+ Add from Home Assistant** window, Irori lists what it switched off, each with
  **Restore** (turns its flow off and switches it back on) and **Forget** (only takes it off the
  list, for one you switched back on in Home Assistant yourself).
- **An automation you had already switched off in Home Assistant is left alone**, and Irori
  never switches it on.
- **The list is kept**, so it survives restarts. What Irori couldn't switch back on yet (Home
  Assistant was away) is switched on as soon as it connects again.
- **If Irori is stopped while a flow is on, its automation stays off in Home Assistant until
  Irori is back.** Switch it on in Home Assistant yourself if you stop Irori for good without
  removing this extension.
- **Removing this extension** first switches back on everything it switched off. If Home
  Assistant can't be reached then, Irori says which automations are still off and doesn't
  remove it yet. **Uninstall anyway** removes it all the same, and those automations stay off in
  Home Assistant until you switch them on there yourself.
- With "Let Irori control devices" off, nothing is switched: the flow stays off, and you're told
  why.

## Going easy on the core

Every extension shares the core's event broadcast, its history queue and the home's write lock.
A big Home Assistant must not crowd out a home's own devices, so this extension holds itself to:

- **At most 2,000 entities.** Past that, those already in the home are kept and the rest wait
  (new ones in the order of their registry ids), and the extension's page says how many more
  qualified and how to narrow it.
- **A sensor reports at most once a second**, the newest value winning.
- **About 150 reports a second in all**, in batches of 15 every 100 ms, the longest waiting first.
  What answers a command goes first.
- **Nothing that didn't change.** A change to an attribute that doesn't change the value Irori
  holds isn't reported. Attributes aren't sent: Irori's typed value has what it uses.
- **One message for availability**, however many entities it covers.

`dev/ha-load` checks this holds against a fake Home Assistant of 2,000 and 5,000 entities.

## Never changes Home Assistant's setup, with one exception

What this extension can send is a closed list, checked again before anything leaves: signing in,
`get_config`, the four registries' `list`, the devices' `list_composite_splits` (which devices an
older one was split into), `get_states`, `subscribe_entities`,
`subscribe_events`, `unsubscribe_events`, `camera/stream` (which only starts a stream to read),
`automation/config` (one automation's setup),
`history/history_during_period` and `recorder/statistics_during_period` (reads of the recorder,
named one by one: its other commands import, clear and rewrite statistics, and are never sent),
and `call_service`.

**The one exception**, by your choice: `automation.turn_off` and `automation.turn_on`, each on
one automation, the twin of a flow you turned on in Irori (above). Nothing else about an
automation is ever sent, and a test fails if anything else can be. Over HTTP it only reads, with a `GET`, from a closed list of addresses: a
camera's or image's picture, a camera's live stream, and an automation's setup. It never touches
Home Assistant's registries or areas, never edits an automation, and it can't unpair anything. A test fails if
anything else can be sent.

`call_service` does act on your home, and it is **on by default**: a command someone gives in
Irori goes to that entity, with a service of its own kind. So Irori can switch, unlock, disarm and
send commands, and Automations flows can do the same. For a read-only try, turn off "Let Irori
control devices": every command is then answered "read-only" and no service call is sent.

## Moving a device to Irori's own extension

When one of Irori's own extensions (Zigbee, ESPHome, MQTT…) reaches a device this one brought
over, both are recognised as one device (the same MAC, IEEE address or serial). The bridged one's
page then has a **Hand over to Irori** button beside Ask and Remove: the device keeps its name, room, spot on the floorplan and history, and
the automations and helpers that use it are changed to use the native one. Nothing is changed in
Home Assistant. It can be handed back from the native device's page. See
`docs/specs/config.md` §3.11.

## Keeping Home Assistant's long-term statistics

Home Assistant keeps an hourly value of each sensor that measures or counts, for as long as it
runs: years of energy totals, for example. To keep them after Home Assistant is gone, open this
extension under **+ Add device** on the Devices page, and in **Import long-term statistics**
choose the sensors. `irori extensions history homeassistant --import-energy` does the same from a
terminal.

- **It copies the hours from before Irori's own**, back to where Home Assistant's begin. What Irori
  recorded itself is never replaced. Importing again adds only what is missing.
- **Only sensors that are in your home in Irori** can be chosen, so add their devices first. One
  handed over to Irori's own extension can be chosen too.
- **It reads Home Assistant and changes nothing there.**
- **Do it before you remove this extension.** What Irori imported for a device goes with the device
  when it leaves the home, unless it was handed over (above).
- Statistics that belong to no entity (those an energy supplier's integration adds to Home
  Assistant directly) are not imported.

## Settings

```toml
[homeassistant]
# Home Assistant's address, as you open it in a browser on this network. With http://, the
# administrator's token travels unencrypted on your local network. Left out or empty: the Home
# Assistant on this machine, at http://127.0.0.1:8123.
url = "https://homeassistant.local:8123"
# In Home Assistant, as an administrator: your profile → Security → Long-lived access tokens →
# Create token. A secret: kept in secrets.toml and never shown again.
token = "…"
# Pass Irori's commands on to Home Assistant: on by default. Off: a read-only try.
commands = true
# Optional, for a certificate no public authority issued: its SHA-256 fingerprint, or your
# certificate or CA certificate as PEM. `none` goes back to public authorities only.
certificate = ""
# Optional: this https:// address is a public name your network's DNS points at Home Assistant.
resolves_locally = false
# Optional: widen or narrow what comes over (see above).
include_integrations = []
exclude_integrations = []
include_areas = []
exclude_areas = []
```

Until `token` is given, the extension waits in "needs setup". With `url` left out or empty, it
connects to the Home Assistant on this machine, at `http://127.0.0.1:8123`, so Irori installed
beside Home Assistant needs no address (`docs/beside-home-assistant.md`). Over loopback the token
never leaves the machine, though another program on it could take port 8123 while Home Assistant
is stopped: on a machine others use too, prefer `https://127.0.0.1:8123` with its certificate. If
nothing answers there, the extension's page says so and asks for the address; it never looks
anywhere else on its own. A token saved without an address belongs to that one: typing an
address later clears it, as for any changed address. The settings page can't save an empty
field, so to go back to this machine, type `http://127.0.0.1:8123`. The address has to be on
the local network: a private, loopback or link-local IP address, `localhost`, or a name under
`.local`, `.home.arpa`, `.internal`, `.lan` or `.home`. A Home Assistant Cloud (Nabu Casa)
address is refused.

A public name is taken only over `https://` with `resolves_locally` on (split DNS), and Irori then
connects only if the name resolves to a local address.

Over `https://`, a certificate is trusted if a public authority issued it for that name. For Home
Assistant's self-signed certificate, enter its SHA-256 fingerprint, or the certificate itself, in
`certificate`: exactly that certificate is then trusted, whatever name it carries. A CA certificate
there also trusts what it issued for the name in the address. A certificate that doesn't pass is
never sent the token, and the extension's page says why.

The token belongs to the address it was entered for. Saving a different address clears it, so it
is never sent to the new host, and the settings page asks for it again; the extension waits in
"needs setup" until it's given. Saving a new token along with the new address keeps the new one.

A token whose user isn't an administrator can sign in but can't read the registries. The
extension then says so on its page and asks for another token there.

## Not yet

- Weather forecasts, a calendar's other events and adding to it, and a to-do list's items
  (reading, ticking off, removing): each kind has its present state and its main action for now.
- Home Assistant's voice pipeline (`tts`, `stt`, `conversation`, `ai_task`, `wake_word`,
  `assist_satellite`): it is Home Assistant's own, not something in the home, so Irori has no kind
  for it. Listed as unmodeled.
- A water heater whose modes aren't ones Irori's water heaters have is listed, with its modes.
- Checking for an update again (`homeassistant.update_entity` isn't the update's own service).
- Keeping a copy of every change Home Assistant recorded (its last 10 days, by default): only
  hourly statistics can be imported, and the changes are read each time. The assistant and a helper's preview
  read Irori's own history only; charts and backtests have Home Assistant's too.
- An attribute's own history between changes of state: a light dimmed without turning on or
  off isn't in what's lent, since only Home Assistant's significant changes are asked for. Each
  change that is has the brightness, position or temperature it had then.
- A welcome step for trying Irori this way (#166), and Irori as a Home Assistant app on Home
  Assistant OS (#171).
