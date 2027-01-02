# Motion design

How the web UI (`crates/irori-ui`) moves, and the rules for adding to it. Motion in Irori is
there to say something — *that worked*, *still working*, *this is where it went* — never to be
looked at. If a change moves something, it goes through this page; if it changes a rule here,
it updates this page in the same PR.

---

## 1. Principles

1. **Expressive, but snappy.** Irori moves like it means it — pages arrive from where they are
   in the sidebar, a tile grows into its page, light pools in the rooms, numbers count to their
   new value — but a control panel is used every day, so nothing makes anyone wait. Controls
   answer in 120–180 ms; the moments that are the point (a page, a floor, a count) take up to
   about 340 ms, arriving fast and settling long.
2. **Motion answers something.** Every animation here explains a change: a switch moved, a
   command is in flight, a page came from that row, the data just arrived. If it explains
   nothing, it doesn't ship.
3. **Follow the thing, not the frame.** Things move from where they were to where they are —
   the sidebar highlight slides to the new page, a device's name travels into its page's
   heading, a drawer opens to exactly its content. Nothing flies in from off-screen.
4. **Live data never replays.** Readings arrive every couple of seconds. An animation that
   plays when something *appears* must never be on something that is redrawn with each
   reading (see §4).
5. **Off means off.** The system's *reduce motion* setting, or Settings → Appearance → Motion,
   turns every animation and transition off. The page must say exactly the same things without
   motion — motion is never the only way something is shown.

## 2. Tokens

Defined on `:root` in `crates/irori-ui/index.html`. Use these rather than new numbers: the off
switch works by setting the durations to zero, so a hard-coded `200ms` escapes it.

| Token | Value | For |
|---|---|---|
| `--dur-fast` | 120 ms | Feedback on something touched: hover colours, a press, a tooltip appearing. |
| `--dur-base` | 180 ms | A small move: the toggle's knob, the gliding highlight, a panel sliding in, a chevron turning. |
| `--dur-layout` | 240 ms | Something that moves the layout around it: a drawer rolling down. |
| `--dur-expressive` | 340 ms | The moments that are the point: a page arriving, a tile growing into its page, a floor changing, a device's name travelling, a light pool fading. |
| `--ease-out` | `cubic-bezier(.2, .7, .3, 1)` | The default: starts quick, settles gently. |
| `--ease-spring` | `cubic-bezier(.34, 1.56, .64, 1)` | For what a finger pushes around: the toggle's knob, a marker leaning in, a chevron turning. A mild overshoot. |
| `--ease-emphasized` | `cubic-bezier(.2, 0, 0, 1)` | For things crossing the page: arrives fast, settles long. Page and floor changes. |
| `--ease-bounce` | `cubic-bezier(.34, 1.9, .5, 1)` | For things *let go of*: a slider's thumb released, a marker put down, a pulled handle springing back. |

Ambient loops (the Live dot, the Start page's ember, a motion sensor's ripples) run slower,
1.8–3.2 s, and are the only things that repeat forever — and only while what they show is true.
**Data arriving** has its own timing: a chart draws its line in over 560 ms, once, when its day
arrives; a number counts to its new value over 420 ms.

## 3. The catalogue

What moves today, and where to find it.

| Where | What | How |
|---|---|---|
| Every button | Eases into hover colours; gives a little (`scale: .97`) under a press. | `:where(button…)` base rule — zero specificity, so each button's own rules win. |
| Toggle | Knob springs across, stretches while held, breathes while a command waits on the device (`.pending`). | `devices/controls/mod.rs` `knob`; CSS `.toggle`. |
| Sliders | Drawn by the page: filled to the thumb (`--fill`), colour temperature as its colours; the thumb swells under the pointer; the label follows while dragging. | `devices/controls/light.rs` `light_controls`, `floorplan.rs` inspector; CSS `input[type="range"]`. |
| Sidebar | The current page is a highlight that glides between entries, and goes with its entry when the sidebar folds or an extension's page joins the list; icons lean in on hover, the cog turns. On a phone it is a bar of icons along the top, with only the page being read spelled out. | `glide.rs`; CSS `.glide`, `.sidebar > .glide`. |
| Changing page | The page arrives from where it is in the sidebar — up from below for a page further down, down from above for one further up; between devices it crossfades. | `transition.rs` (View Transition API through the router); CSS `::view-transition-*`. |
| List → device | The list slides aside and the device's name travels from its row into the heading; back reverses it. | `transition.rs`; only the opened device's name carries a transition name. |
| Start tiles | A tile grows into the heading of the page it opens, while the page rises in behind. | `transition.rs` `expand`; the tile and the new `.page-head` are `hero`. |
| Rows that fold | A group of devices, a section of Settings, a floor: the chevron turns and a drawer rolls down to exactly what's inside, and back. Nothing arrives on its own — every row starts where it was left, Settings folded. | `fold.rs`; CSS `.fold-row`, `.chevron`, `.drawer`. |
| Arrows | Whatever opens in place has one arrow: to the right while it is closed, down while it is open. A few words in the middle of a page fold the same way (`quiet_fold`), never with the browser's own `<details>`. | CSS `.chevron`, `.unroll-mark`, `.quiet-fold`. |
| Buttons by their job | One look each, on every page: `primary` is what a form or window is for, filled, and last in its row after Cancel; `danger` takes something away and is quiet until it is pointed at; `danger-solid` is the answer that does it; `adder` adds one more, a plus and what it adds, the plus turning to a cross while its form is open. Questions are asked in Irori's own window (`Confirm`), never the browser's. | `modal.rs` `Confirm`; CSS `button.primary` and after it. |
| Switchers | Which view, what a list is grouped by, chart or table, which log lines: one highlight slides to the chosen one and takes its width. | `segmented.rs`, `glide.rs` `across`; CSS `.switcher > .glide`. |
| Regrouping a list | Devices and Entities, grouped another way: each row on show travels from where it was to where it now belongs, and the headings change behind them. Past 80 rows the list just changes. | `devices/tables.rs` `regroup`, `transition.rs` `around`; rows carry `--vt`, named only under `html[data-nav="regroup"]`. |
| Entity list history | The same drawer as a device's page, on every row of the Entities list. It stays down, and its chart stays drawn, while readings arrive. Regrouped, the drawer is still down and its day is not asked for again, though the chart draws its line in once more. | `history.rs`, `devices/tables.rs` `entity_row`, `device.rs` `history_panel`. |
| System meters | A bar grows to its figure when the machine answers and moves when the figure does; turns red when nearly full; opens, like any drawer, to what's behind the figure and its last day as a chart. | `machine.rs` `meter`; CSS `.meter-fill` (a transition on `scale`). |
| Floors and rooms | "Add room" opens where the room will appear, its plus turning to a cross; Remove widens into "Remove?" before it does anything; while something is dragged, only what is under the pointer lights up, a folded floor opens when lingered over, and what was dropped travels to where it landed. | `places.rs`; CSS `.namer`, `.icon-button.asking`, `.over`, `html[data-nav="place"]`. |
| Controls that follow what a thing is doing | A player, a lock, a cover or a valve only offers what makes sense now, and its row is drawn once and kept, so the change happens in place: Play turns into Pause, Stop and the volume fold away when it's off, Lock gives way to Unlock, a padlock's shackle lifts and drops (works up and down while the bolt moves, shakes once if it jams). | `devices/controls/mod.rs` `kept`, `glyph`, `tuck`; `media_player.rs`, `lock.rs`, `opening.rs`; CSS `.tuck`, `.glyph`, `.padlock`. |
| Changing a name where it stands | A pencil beside a name, quiet until its row is pointed at; pressed, the name becomes a field in the same place with its own tick and cross, rising in once. | `inline.rs`; CSS `.editable`, `.pencil`, `.inline-edit`. |
| Extension cards | A card lifts a little under the pointer; its gear leans; a mark sits on the log button when the log has an error in it. | `extensions.rs` `card`; CSS `.ext-card`, `.ext-settings-btn`, `.ext-mark`. |
| Choices | A mode, a tone, a room: buttons in a row, the chosen one sunk with an ember edge. Hover and press are the button's. | `choices.rs`; CSS `.choices`. |
| Live numbers | A reading counts to its new value and lifts or drops into place in ember, the way it went. | `count.rs`, for anything marked `data-n`. |
| Device page history | The reading is the button — or pull it down; a drawer rolls down to its content; a number's day is a chart that draws itself in and then **grows with each new reading**, with a crosshair, a tooltip and arrow-key stepping. | `device.rs` `EntityRow`, `chart.rs`, `gesture.rs`; CSS `.unroll`, `.drawer`, `.chart-*`. |
| Swiping a toggle | The knob follows the finger; let go past halfway and it switches, springing home from where it was let go. | `gesture.rs`, `devices/controls/mod.rs` `knob`. |
| Floorplan | Tools and floor highlight glide; the toolbar, pickers and inspector slide in; markers lean in, lift when held and settle with a bounce when put down; a lamp's pip warms up and rings once; the picked room and the line being drawn march. | `floorplan.rs`; CSS `.floorplan …`. |
| Floorplan zoom wheel | On the floorplan and the network map. A knurled strip over the zoom buttons, faint until reached for. Its ridges are a pattern slid along by the zoom itself (`--roll`, a turn for every doubling), so it rolls whatever did the zooming and springs to rest after a button's jump; held, it follows the hand with no easing. | `floorplan/zoom.rs`; CSS `.zoom-wheel`. |
| Floorplan drawing aids | The diamond on the middle of a wall swells and fills as it takes hold of the point being drawn; guide lines and angle labels only appear and move, never animate in. | `floorplan/snapping.rs`, `floorplan.rs`; CSS `.middle`, `.guide`, `.angle`. |
| Floorplan ambience | A lit light pools warm light, as bright as the light and clipped to its room's walls; a motion sensor ripples across its room while it senses someone; changing floor, the plan sinks away and the next floor comes down (or the reverse). | `floorplan/ambience.rs`, `transition.rs` `around`. |
| Windows | A window rises into place while the page dims behind it. It takes the keyboard's focus as it opens, keeps Tab inside it, and hands the focus back to what opened it. | `modal.rs`; CSS `.modal`, `.modal-backdrop`. |
| Add device | The extension cards arrive one after another; picking one grows it into the next step's heading while the step slides aside (Back reverses it); found devices come in one after another, one that turns up later glows once; **Add** turns into a ring, then a check that draws itself, and the card folds away as the device appears under "In your home"; while it's listening and has found nothing, a ring pings to say so; the button's count pops in. | `devices.rs` `AddDevice`, `ProtocolStep`; `transition.rs` `step`, `name_target`; CSS `.protocol-card`, `.device-card`, `.add-one`, `.listening-ring`, `.count-badge`. |
| Helper builder | The kinds come in one after another as the window opens, each lifting under the pointer with its icon leaning; picking one pops its icon into the heading. Filled in by the assistant, every field glows ember once and settles, a little after the one before; a second filling-in glows again. A group's members and a choice's options pop in as chips; a schedule's hours are ember bars on a day's line that slide and stretch as their times change, and its **+** turns as it's pointed at. The check below is one line that changes in place: its mark turns while it checks, lights ember when the helper would be made, and goes the error's colour with the reason when it wouldn't. **Create** is Add device's: a ring, then a check that draws itself, and the window goes. | `devices/builder.rs` `HelperBuilder`, `picker`, `week`, `check_line`; CSS `.kind-card`, `.builder-body[data-filled]`, `.chip`, `.week-block`, `.builder-check`, `.add-one`. |
| Helper preview | Below the builder's form, what the helper would have said over the last day, drawn with the history drawer's chart or timeline and changing in place as its settings do; one a person sets has its own control to try, and a press says "Pressed 2×", popping in again with each press. | `devices/builder.rs` `tried`, `try_here`; CSS `.builder-preview`, `.builder-pressed`. |
| Helper rows | The Helpers tab is the entities list for helpers. A row's pencil leans as it's pointed at; the bin's lid lifts and tilts, and pressing it folds the question out beside it ("Remove" / "Keep"), folding back on Keep. | `devices.rs` `helper_bits`, `inline.rs`; CSS `.icon-button.trash`, `.trash-lid`, `.remove-ask`, `.icon-button.pencil`. |
| A button's presses | Its drawer draws the last day as a line, each press a mark that springs up in turn as the drawer opens, the latest few listed with who pressed. | `device.rs` `presses`; CSS `.press-track`, `.press-mark`. |
| A camera | Its red dot breathes while it records. In its drawer, a new picture every few seconds fades in over the last, only while the drawer is open and the page is in view. | `controls/camera.rs`; CSS `.camera-dot`, `.camera-view`. |
| Permit joining | Between the press and the network's own word that it opened (or closed), a small ring turns in the button beside "Opening…" or "Closing…", so the wait reads as work, not as a press that missed. While the network is open the button is its countdown: a ring springs in and drains with the time left, which is also written beside it (`0:47`); hovering or focusing swaps the words to "Close now", and a press closes it. The ring eases between clock readings, so it glides; with motion off it steps and the written time carries it. Driven by how long the server says is left, never by a timer started on the press, so a reload or a second tab shows the same. | `devices.rs` `ProtocolActions`, `closing_times`; CSS `.add.join-open`, `.add.join-waiting`, `.join-wait`, `.join-ring`, `.join-words`. |
| Network map | Devices → Network map: the devices hold still and the links move. A state that arrives runs from its device along its path to Irori as a spark, a moment later and at a moment of its own, and at most one a device every 10-18 s (the rest fold into it; sparks leave one at a time, ≥ 350 ms apart), so a busy home doesn't fire everything together; a command goes out and back at once; a link hums harder the more it carries, and a ripple from a busy device rattles the links it crosses. The warp-grid backdrop bends under those ripples and follows the pointer; the coverage backdrop shows where each network reaches. **Scan network** sweeps the map. Changing layout eases every device to its new place, nearest Irori first. A device dragged follows the pointer with its links, and stays where it's let go; Reset layout eases them all back. Zoom (the floorplan's wheel and −/+/home, a pinch, or Ctrl+scroll) closes in at once, with no easing, up to 4 times (a pinch or scroll about the pointer, the buttons about the middle); zoomed in, the empty map is dragged (or scrolled, or moved with two fingers) to move along it, and stops at its edges. In a quiet spell (no message for 4 s) the mesh shows made-up traffic of its own: this is the one place motion answers nothing, kept on purpose because the owner asked for a map that looks alive; it never counts as a message. Runs only while the tab is chosen, the browser tab is in view and motion is on; with motion off the map is drawn once per change, and the panel's message list says what arrived. Sound, off by default, plays each spark as a note pitched by network. | `network_map.rs`, `network_map.js`; CSS `.network-map`, `.nm-*`. |
| Log window | A line that arrives while the window is open fades in where it lands; the copy button's clipboard gives way to a check that draws itself, or shakes when the browser refused. | `log_window.rs`; CSS `.log-row.fresh`, `.log-copy`. |
| Welcome | The first time IroriOS is opened: the page dims and a card rises in; the mark's frame pops in and its ember catches, once, then burns like the one on Settings. Each of its four steps slides away to the side it's leaving by while the next comes in (`step-in` / `step-out`), the card widening for the map; the dots along the bottom follow, the current one drawn out into a dash. The repeat-password field rolls down only once there is a password to repeat. Done is a ring that closes and a check that draws itself in it. | `welcome.rs`; CSS `.welcome`, `.welcome-mark`, `.welcome-dots`, `.welcome-check`. |
| Signing in | A name and a password, under the mark with its ember burning. A wrong password clears the field and the field shakes its head, each time. | `welcome.rs` `SignIn`; CSS `.signin-password.wrong-a` / `.wrong-b`. |
| The map | OpenFreeMap drawn by MapLibre, in the page's paper and ink. It fades in once it has drawn. Sent to a place that was searched for, it flies there, pulling back on a long trip so the land between is seen going by; the page's own + and − ease it a whole zoom at a time. With motion off, or out of sight, it is simply there. | `map.rs`, `map.js` `flyTo`, `zoomBy`; CSS `.map-canvas`. |
| The pin | Irori's mark on a stem. It leans in under the pointer, lifts while it's held with its shadow dropping away, and is put down with a bounce and one ember ring, like a marker on the Floorplan. | `map.js` `pinElement`, `land`; CSS `.map-pin`, `.held`, `.landed-a` / `.landed-b`, `.map-pin-ring`. |
| Location and users rows | What a search found rolls down under the search and away again; Save turns into a ring and then a check that draws itself; a person's password form rolls down under their row; Remove widens into "Remove?" first. | `place.rs`, `users.rs`; CSS `.place-found`, `.add-one`, `.person-key`. |
| A time of day (Automations) | A 24-hour dial, noon up and midnight down, its night half shaded from the home's own sunset round to its sunrise. The hand is dragged (five-minute steps, the knob swelling while held) and the time in the middle follows; typed, the hand turns to it the short way round. Day chips light in ember and give a little under a press. "Next: tomorrow at 06:52" fades in when the engine answers. | `extensions/automations/app/src/clock_forms.rs` `dial`, `glide`; CSS `.dial`, `.day`, `.clock-next`. |
| A window of time (Automations) | The same dial, with the stretch of the day the window holds for lit in ember: between two hands, from one hand to midnight, or from midnight to one. Between, After and Before are one switch, its chosen one sliding under its name; going from one to another, the hand that changes meaning turns to its new time and the lit stretch goes with it. Under it, a dot that is green while the window holds and red while it doesn't, by the clock at home. | `clock_forms.rs` `time_window_form`, `span_switch`, `holds_line`; CSS `.spans`, `.dial-span`, `.check-dot`. |
| The sun (Automations) | The day as an arc over a horizon, with dawn, sunrise, noon, sunset, dusk and midnight as stops. Picking one sends the sun along its arc to it, never across the chord, and the sky behind warms as it climbs and darkens as it sinks; the offset slider nudges it along live while it's dragged. The disc's glow breathes. | `clock_forms.rs` `arc`, `travelling`; CSS `.sun-arc`, `.sun-disc`, `.sun-sky`. |
| A window of the sun (Automations) | The same arc, with the stretch the window holds for lit along the sun's own path, on through the night if that is the way round. Its two ends are two cards; the one being set is ringed in ember, and pressing the other sends the sun along its arc to that end. Each end's offset slider moves the sun and the lit stretch live. | `clock_forms.rs` `sun_window_form`; CSS `.sun-span`, `.sun-end`. |
| Checks on a node (Automations) | Every check a condition makes is a line on its node with a dot: green with a soft ring while it holds, red while it doesn't, a dashed ring when it can't be told. The dot is redrawn with every reading, so it only ever changes colour, by a transition; it never animates in. | `canvas.rs` `NodeCard`, `checks.rs` `holds_now`, `windows.rs`; CSS `.check-dot`. |
| A light's colour (Automations) | Warm to cool is a slider whose track is the colours themselves; a dot beside it and the words under it ("2700 K · warm white") follow the thumb while it's dragged. A colour is a well and a row of swatches that swell under the pointer; the chosen one is ringed. On the canvas the node carries the colour as a dot. | `inspector.rs` `LightLook`; CSS `.kelvin`, `.look-dot`, `.look-pick`, `.look-swatch`. |
| A flow as JSON (Automations) | A button in the editor's bar (and on a node) opens a window that rises into place while the page dims, as the shell's windows do. The text in it is coloured by what each piece is, as it's typed. Copy's clipboard gives way to a check that draws itself, or the button shakes its head when the browser refused. | `inspector.rs` `JsonButton`, `JsonEditor`, `irori-ui-kit` `json`, `clipboard`; CSS `.json-backdrop`, `.json-window`, `.json-box`, `.json-copy`. |
| Ambient | Live dot breathes (still when the core stops answering); the Start ember flickers; Start tiles stagger in; a banner drops in. | CSS `.dot.ok`, `.start-ember`, `.tiles .tile`, `.banner`. |

## 4. Rules

### Nothing that is redrawn animates on appearing

The device list, the Floorplan's markers and drawing, and the inspector are rebuilt when the
home changes — every reading, and on the Floorplan every pan. An entrance animation there would
replay every couple of seconds. So:

- **On redrawn things, use transitions on a state change** — a class or attribute that flips
  (`aria-pressed`, `.on`, `.chosen`). Leptos updates those in place, so the transition plays
  once, when the state really changes.
- **Entrance animations only go on things that appear once** per visit or per action: a page's
  fixed markup, a panel that opens on Edit, a banner that appears when trouble starts.
- **Use `animation-fill-mode: backwards`**, not `both`, for entrances: once it has played, an
  entrance shouldn't hold `transform` or `opacity` over the element's own hover styles.

### A control that changes shape is drawn once

Most controls are drawn again from each reading, which is fine for a reading and a switch.
One whose buttons depend on what the thing is doing can't be: a button that is drawn again
can't turn into another, and a slider drawn again leaves the finger. Those go through `kept`
(`devices/controls/mod.rs`): drawn once, with the state arriving as a signal, and everything
that changes is a class or an attribute that flips. A button that only sometimes applies is
wrapped in `tuck`, which folds it to nothing and makes it `inert`, rather than being left out.

### Move with the individual properties

Many elements are already placed by their `transform` (the Floorplan's markers are
`translate(-50%, -50%)`). Animate `translate`, `scale` and `rotate` — the individual properties —
so motion adds to the placement instead of replacing it.

### Keep layout motion to the layout's own size

A drawer opens with `grid-template-rows: 0fr → 1fr`, so it opens to exactly its content and
closes the same way. Keep it mounted, so it can roll up as well as down, and make it `inert`
while closed so nobody tabs into what they can't see. Where content is still loading, hold its
final height (the chart's waiting shimmer), so nothing jumps when it arrives.

### Choosing highlights glide

Where one item in a column is chosen — the sidebar's page, the Floorplan's tool, its floor —
or one in a row of a switcher (`segmented.rs`), the choice is a `<span class="glide">` that
`glide.rs` moves to the chosen item (`glide` down a column, `across` along a row). It lands
without travelling the first time, and fades out where nothing is chosen. Where the column
becomes a row (on a phone), CSS hides it and the chosen item draws its own highlight.

A choice is not the only thing that moves the chosen item: the sidebar folds and its entries
shift down, a tab's count grows a digit. `glide.rs` watches the size of the list and of what
is directly in it (a `ResizeObserver`), and measures again when one changes, so the highlight
is never left standing where the item used to be.

### Every page change says where it's going

The router asks the browser for a view transition on every page change; `transition.rs` says
which change it is as `data-nav` on `<html>`, and CSS animates by it:

| `data-nav` | When | What moves |
|---|---|---|
| `down` / `up` | To a page further down / up the sidebar. The assistant is the mark at the very top; an extension's own page sits between Extensions and Settings. | The page rises from below / drops from above; the shell stays put, its highlight gliding on its own. |
| `into-device` / `to-list` | The device list ↔ a device | Sideways, and the device's name travels between its row and the heading. |
| `tile` | A Start tile, clicked | The tile grows into the new page's heading row. |
| `fade` | Between two devices, or anywhere the sidebar doesn't list | A crossfade. |
| `floor-up` / `floor-down` | Changing floor on the Floorplan (`around`) | Only the plan. |
| `step-in` / `step-out` | Into an extension's screen in the Add device window, and back (`around`, `step`) | Only the window's step; the picked card and the step's heading (`add-hero`) become each other. |
| `regroup` | A list grouped another way (`around`) | Only its rows, each to its new place. The page itself changes at once. |
| `place` | A device dropped on an area, an area on a floor (`around`) | Only chips and areas, the dropped one to where it landed. |

A new kind of change gets a row here, a case in `navigation`, and a test.

Rows that travel (`regroup`, `place`) each need a name of their own, so they carry one as
`--vt` and CSS turns it into a `view-transition-name` only while that change is under way —
never on a page change, where every row would lift out of the page. Only rows that are on show
are named: one inside a folded group would be pictured where it is laid out and fly out of a
group that isn't showing it.

### Numbers that change count, through `data-n`

Give an element `data-n="<value>"` and the number inside it (its first text node) counts from
its old value to its new one when it changes, then lands on exactly the text Leptos wrote
(`count.rs`). It also gets `data-moved` for the ember lift or drop. Nothing else is needed; a
number seen for the first time just appears. Keep the markup the same shape for numbers and
words (`data-n` is simply absent for words), so the element is updated in place.

### What a gesture is in the middle of lives on the element

Rows are redrawn as readings arrive — in place, but with fresh handlers — so a drag in progress
keeps its state in `data-*` attributes on the element, not in Rust (`gesture.rs`). A drag is
never also the click that follows it (`swallow_click`). Where a gesture belongs to an element,
set `touch-action` so the page doesn't take it for a scroll.

### Always draw what fades both ways

Something that should fade out as well as in is always drawn and made transparent, never
removed: every light has its pool, at opacity 0 when off. Removing it would make it blink out.

### A view transition's update never waits for a frame

`transition::around` wraps any change that isn't a page change (a floor) in a view transition.
The browser holds frames back until the update answers, so the update waits for Leptos with a
zero-length timeout — waiting for an animation frame there waits forever. Two elements may never
share a transition name in the same picture, or the browser skips the transition: that is why a
Start tile is `hero`, not `page`.

### What a form shows moves, even though the form is built again

The Automations inspector builds a node's form again after every edit, so nothing in it is "the
same element" from one value to the next and a CSS transition has nothing to run on. A value
that should travel (the dial's hand, the sun) is therefore moved by the page: what was shown
last is remembered, and the new form starts there and glides to where it now is
(`clock_forms.rs` `glide`, 340 ms, the same as `--dur-expressive`). Two rules come with that:

- It asks whether motion is off (`data-motion`, and the system's own setting) and lands at once
  if so. The stylesheet's off switch can't reach a script.
- While something is dragged, the form keeps the value to itself and only writes it down when
  it is let go. Writing on every move would build the form again under the pointer.

The map's trip is MapLibre's own (`map.js` `flyTo`), and is asked the same question first: with
motion off it jumps.

### Charts

Charts follow the dataviz rules (`dataviz` skill): one series, so no legend; a 2 px line in the
ember; solid hairline gridlines on round numbers; the latest value labelled at the line's end;
a crosshair and tooltip on hover, the same on keyboard focus (arrow keys, Home, End); and a table
of the same data a click away. A step line, not a slope, for readings that hold until the next.
Motion: the line draws in once, the area settles in behind it, now's dot lands and rings once.

### Off, and reduced motion

Both the media query and `data-motion="off"` on `<html>` zero the tokens and set
`animation: none; transition: none` everywhere, view transitions included. The rules hang off
`<html>` and not `.shell`, because the sign-in page and the welcome are drawn beside the shell
and have to obey the switch too. Anything that uses the tokens is covered for free; anything
that draws its own motion (a script-driven animation, a new pseudo-element tree) needs adding
to those rules.

Two things follow from "the page must say the same things without motion":

- **Draw the end state, animate the arrival.** A tick that draws itself is drawn in its plain
  styles and animated *from* undrawn (`@keyframes draw`, `backwards`). The other way round —
  undrawn in its styles, drawn by an animation that fills `forwards` — leaves nothing on the
  page when animations are off.
- **A bar that only says "busy" gets a still form.** A band sweeping along a track, stopped
  part-way, reads as that much done. With motion off the whole bar is tinted instead
  (`.ext-btn .bar`, `.update-bar.unsaid`, `.assistant-progress.unknown`).

### One name, one set of keyframes

`@keyframes` names are shared by the whole stylesheet, and a second set under a name already
taken quietly replaces the first for everything that uses it. Look for the name before adding
one, and reuse what is there (`rise`, `settle`, `pop`, `drop-in`, `draw`, `turn`, `shake`).

## 5. Adding motion — a checklist

1. Which of §1's questions does it answer? If none, stop.
2. Pick a token from §2. No new durations or easings without changing this page.
3. Is the element redrawn when readings arrive or the view pans? Then it transitions on a state
   change, never animates on appearing (§4).
4. Placed by `transform` already? Use `translate` / `scale` / `rotate` instead.
5. Turn Motion off in Settings and check the page still says the same thing.
6. Check it in the browser (§6). The download budget is 5 MB, so there's room — but CSS is still
   cheaper than code, and a new reactive type in Rust costs more than it looks.
7. Add it to §3's catalogue.

## 6. Checking it

What we've used to prove motion does what it should, in headless Chrome over the DevTools
protocol:

- **Nothing replays:** listen for `animationstart` on `document` (capturing) for a few seconds
  while readings arrive, while panning, while editing — the list should stay empty.
- **Things update in place:** keep a reference to an element, cause the change, and check it's
  still `isConnected` — if the node was replaced, its transition never played.
- **Catching the middle of a movement:** `element.getAnimations()`, then `pause()` and set
  `currentTime`, then screenshot. `Animation.setPlaybackRate` slows everything, but doesn't
  reach every transition.
- **The off switch:** with Motion off, and with `prefers-reduced-motion: reduce` emulated,
  `getComputedStyle(el).animationName` is `none` and transition durations are `0s`.
