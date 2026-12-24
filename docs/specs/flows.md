# Spec: flows — the first-party automation engine

Status: **accepted** (X19). The engine behind the **Automations** extension
(`extensions/automations`). Changes go through a PR that updates this file,
`crates/irori-flow-types`, `crates/irori-flows`, `schemas/flow.schema.json`, and
`fixtures/types/flow/` together.

It's written against the pillars in [automations.md](automations.md) Part A and runs on the
contract in Part B. It reuses the typed building blocks of the sequential engine spec
([rules.md](rules.md)): trigger, condition and wait shapes, services, durations, the CEL
expression surface, and the registry type-check. It does **not** reuse the rule document: a flow
is a graph, not a list.

---

## 1. Key decisions

| # | Decision | Why |
|---|---|---|
| F1 | **A flow is a directed graph** of nodes and wires, drawn freely on a canvas. A wire may lead back to an earlier step, so steps can go round a **circle** (§2.3.1): blink a light while a door is open, retry until something answers. A run takes at most 256 steps however it goes round; a circle with no way out is warned about. Flows that run other flows (§2.2.2) don't run each other in a ring. | Several triggers, branches, parallel paths, merges and loops fit in one picture (pillar 1). The step limit keeps every run finite; the trace lists each time round in order. |
| F2 | **One trigger firing is one run.** Every path it takes carries the same `run_id`. | A trace is one object with one outcome, even when paths fork (pillar 4). |
| F3 | **Mode is per flow**: `single` (default), `restart`, `queued { max }`, `parallel { max }`, max 1–32. | Same as rules.md K7. With several triggers, a door-open firing in `restart` cancels the motion run's wait: one flow, one thing going on. |
| F4 | **Fork is implicit, merge is explicit.** A port with several wires runs them all. Paths that forked meet again only through a `join` (`all` or `first`); the validator warns otherwise. Paths that split at *different ports of one exclusive node* (a gate's yes/no, a wait's matched/timeout, a switch's cases) never both run, so they rejoin freely. | Node-RED's "a node runs once per message that arrives" is what multiplies runs nobody meant to have. |
| F5 | **Node ids are stable names** (`motion`, `dark`), chosen when the node is created. Traces key `(flow_id, version, node_id)`. | Adding a node doesn't renumber the others, unlike tree paths. |
| F6 | **Layout is not the definition.** `layout` (x/y per node), `groups` (branch names), `enabled` and `owner` are left out of the version hash; `nodes` keys and `wires` are sorted before hashing. | Dragging a node, or tidying the file, or handing a flow to the home when its owner leaves, must not fork a flow's history (pillar 8). |
| F7 | **Sans-IO engine.** The engine never awaits, sleeps or reads the clock: it's handed events and "now", and hands back calls to make and trace records. | The same code runs live, in a dry run with a virtual clock, and in a backtest over history (pillar 7), with nothing to mock. rules.md §14's async traits were for a different engine; this one chooses replay first. |
| F8 | **Unavailable fails closed**, as rules.md K5: `num()` of an unavailable sensor is an error, a condition that errors is `no`, a `for` hold resets. | A three-hour-old lux reading must not turn lights on. |
| F9 | **In-flight calls are not cancelled** when a run is superseded or aborted; waits, delays and joins are. | rules.md K8. |
| F10 | **Validation is on the server** (the extension), not in the page. The page shares the flow *types* (`irori-flow-types`, no CEL) and asks the engine to check a draft. | CEL has never been compiled to wasm; the page stays small and the check is the same one that arms the flow. |

---

## 2. The file

`$CONFIG/flows/<id>.json`, one flow per file, filename = `id`. Git-friendly, hand-editable, and the
same file the canvas saves (rules.md D18).

```json
{
  "id": "hallway_motion_light",
  "name": "Hallway motion light",
  "mode": "restart",
  "nodes": {
    "motion": { "type": "trigger", "trigger": { "type": "state", "entity": "binary_sensor.demo_movement_occupancy", "to": true } },
    "dark":   { "type": "gate", "condition": { "type": "expr", "expr": "num('sensor.demo_luminosity_illuminance') < 30" } },
    "on":     { "type": "call", "service": "light.turn_on", "entity": "light.demo_hall_light", "data": { "brightness_pct": 60 } },
    "clear":  { "type": "wait", "until": { "type": "state", "entity": "binary_sensor.demo_mmwave_occupancy", "is": false, "for": "2m" }, "timeout": "10m" },
    "off":    { "type": "call", "service": "light.turn_off", "entity": "light.demo_hall_light" }
  },
  "wires": [
    ["motion", "dark"],
    ["dark:yes", "on"],
    ["on", "clear"],
    ["clear:matched", "off"],
    ["clear:timeout", "off"]
  ],
  "layout": { "motion": [0, 0], "dark": [280, 0], "on": [560, 0], "clear": [840, 0], "off": [1120, 0] }
}
```

### 2.1 Top level

| Field | Type | Required | Default | Notes |
|---|---|---|---|---|
| `id` | `RuleId` slug, 1–64 | yes | | Equals the file stem |
| `name` | `Name` | yes | | |
| `description` | `Description` | no | | |
| `owner` | user id | no | the home's own | Whose it is ([access.md](access.md) §4). Checked as that person: against the rooms they have and what they may send. Set by the extension from who saved it, never from what the page says. Not part of the version |
| `enabled` | bool | no | `true` | Not part of the version |
| `mode` | as rules.md §8 | no | `"single"` | |
| `nodes` | map of node id → node, 1–128 | yes | | Node id: `ObjectId` slug |
| `wires` | array of `[from, to]`, 0–512 | no | `[]` | `from` is `node` or `node:port`; `to` is a node id |
| `layout` | map of node id → `[x, y]` | no | `{}` | Canvas position, finite numbers. Not part of the version |
| `groups` | map of node id → `Name` | no | `{}` | Names given to the canvas's branch backgrounds, by the node each starts at (a branch by its first trigger, a part of one by its first node). Not part of the version |
| `callable` | `{ inputs? }` | no | | Other flows may run this one from a `run` step (§2.2.2). `inputs`: map of name (`ObjectId` slug, not `round`) → `"text"`, `"number"` or `"bool"`, or `{ "type": …, "default": … }` for one a caller may leave out; at most 16. Such a flow has one `called` trigger. Part of the version |
| `home_assistant` | `{ entity_id, id }` | no | | The Home Assistant automation or script the flow was brought over from (§8). An automation is its twin: Home Assistant goes on running it while the flow is off; turning the flow on switches it off there. Set only by bringing one over; a save keeps what the saved flow had, whatever the page sends, and so does `enabled` for a flow with a twin: it's turned on only by `flows.enable` with `hand_over`. A flow made from a script (`script.…`) has no twin to switch off, so it turns on and off like any other. Absent for a flow made in Irori. Not part of the version |

Unknown fields are rejected everywhere.

### 2.2 Nodes

| `type` | Fields | Output ports | Does |
|---|---|---|---|
| `trigger` | `trigger`: a rules.md §5 trigger (`state`, `time`, `sun`, `event`, `startup`), or `called` | `out` | Starts a run. Has no inputs. `called` (`{ "type": "called" }`) is where a run from another flow's `run` step starts; only a callable flow has one, and only one (§2.2.2) |
| `gate` | `condition`: a rules.md §6 condition (incl. `all`/`any`/`not`) | `yes`, `no` | Checks once, now |
| `switch` | `cases`: 1–16 conditions | `case_1` … `case_N`, `else` | The first case that holds |
| `call` | `service`, `entity`, `data?` (rules.md §7.1, and §2.2.1) | `out`, `error` | Calls a service. A failure goes to `error`; if nothing is wired there, the run ends with `error` |
| `set` | `name`, `expr` | `out` | Works out a run variable, read with `var('name')` or by a later `call`'s settings. The canvas calls it "Calculate" |
| `delay` | `for`: duration | `out` | Waits |
| `wait` | `until`: a rules.md §7.3 matcher, `timeout`: duration | `matched`, `timeout` | Waits for a level to hold (for `for`, if given) |
| `join` | `mode`: `all` \| `first`; `timeout` (required for `all`) | `out`, and `timeout` for `all` | Merges paths of one run |
| `stop` | `reason?` | — | Ends the whole run, `completed` |
| `run` | `flow`: a callable flow's id; `inputs?`: name → value; `repeat?`: `{ times }` or `{ until, at_most }` | `out`, `error` | Runs that flow and waits for it to end (§2.2.2), round after round with `repeat`. Its `stop` or a normal end goes to `out`; an error, or not being able to run, goes to `error`; if nothing is wired there, the run ends with `error` |

`from` without a port means `out`; naming `out` on a node that has no `out` port is an error.

#### 2.2.1 Settings worked out when the call runs

A call names any standard service of any kind (`cover.set_position`, `climate.set_temperature`,
`select.select_option`; [rules.md](rules.md) §"Services a rule may name"), and its `data` is that
service's own fields.

Each number in a call's `data` (a light's `brightness_pct`, a blind's `position`, a thermostat's
`temperature`) is either written down or an object `{ "expr": "…" }`: an expression giving a
number, worked out from the home as it is when the call runs. Typically it reads a calculation
made earlier in the run:

```json
"level": { "type": "set", "name": "level", "expr": "round(clamp(70 - num('sensor.demo_luminosity_illuminance') / 600 * 25, 45, 70))" },
"on":    { "type": "call", "service": "light.turn_on", "entity": "light.demo_hall_light",
           "data": { "brightness_pct": { "expr": "var('level')" } } }
```

- It's checked like any other expression (§4): it must give a number, every `var()` it reads must
  be set on every path to the call, and what it reads is part of what the flow watches.
- The result is brought into the field's own range (1–100 for `brightness_pct`, 0–100 for a
  blind's `position`), and rounded where the field takes whole numbers; a thermostat's
  temperature keeps its half degree. The step's note says so ("brightness_pct 57.5 → 58"), and
  the call detail holds the number sent.
- Only a field that takes a number can be worked out. A mode or an option is written down.
- If it can't be worked out (an unavailable sensor, say), nothing is sent and the call fails:
  `error` if that's wired, the run ends with `error` if not.
- A number written down is stored as it always was, so flows saved before this keep their
  version.

A lock's or an alarm panel's `code` is never written down: a flow is a file people share and
keep in git. It names a code kept in `secrets.toml`, under the automations extension's own
table ([config.md](config.md) §3.4):

```json
"unlock": { "type": "call", "service": "lock.unlock", "entity": "lock.front_door",
            "data": { "code": { "secret": "front_door" } } }
```

```toml
[automations.codes]
front_door = "4321"
```

- Only `code` can come from a secret, and only on a service that takes one. A code written down
  is refused when the flow is saved.
- It's read when the call runs. The flow, its versions, the step's call detail and anything kept
  across a restart hold the name, never the code; the step's note says "code from secret
  front_door". A backup holds the code only in its copy of `secrets.toml`, like every other
  secret ([backup.md](backup.md) §2).
- A name with no code in the table fails the call and nothing is sent: `error` if that's wired,
  the run ends with `error` if not.
- A dry run or a backtest never reads it: nothing it does is sent.
- A change to the table restarts the extension, which reads it again.

#### 2.2.2 Flows that run flows

A flow marked `callable` is one other flows can run, the way a script is in other systems:
"announce", "feed the cats", "blink a light". It starts at its `called` trigger, and a `run` step
of another flow runs it:

```json
"callable": { "inputs": { "level": "number", "room": { "type": "text", "default": "hall" } } },
"nodes": { "called": { "type": "trigger", "trigger": { "type": "called" } }, … }
```

```json
"announce": { "type": "run", "flow": "announce", "inputs": { "level": { "expr": "var('level')" } } }
```

- **Inputs.** Each is written down (text, a number, true or false) or worked out from an
  expression when the step runs (`{ "expr": … }`, as a call's settings are, §2.2.1, but of any of
  the three kinds). An input left out takes its default; one without a default has to be given.
  In the called flow each is read with `var('name')`, as a `set` value is, on the paths from its
  `called` trigger. Every called run also has `var('round')`: 1, or the round of a repeat.
- **One run.** The called run is part of the caller's run: it has its own run id, and its record
  goes into the `run` step's trace (§6), not into the called flow's own list of runs. The called
  flow's `mode` is about its own triggers: it doesn't turn a caller away, and each caller gets
  its own run.
- **How it ends.** `completed`, or `stopped` by a `stop` node, sends the caller on by `out`. An
  `error`, or the called run being cut short (the called flow turned off, edited or deleted
  while it ran), goes to `error`. So does a flow that can't run when the step comes: turned off,
  not armed, or gone. Cancelling or superseding the caller cuts the called run short with it.
- **Access.** A person's flow runs only that person's own flows. The home's flows run any flow.
  A called flow is armed as its own owner (§4), so it never reaches more than the flow that runs
  it.
- **Repeat.** `"repeat": { "times": 3 }` runs the flow 3 times, one round after another.
  `"repeat": { "until": <condition>, "at_most": 10 }` runs it until the condition (a §5 condition
  of rules.md, as a `gate` takes) holds, checked in the caller after each round; if it still
  doesn't after `at_most` rounds, the step ends by `error`. `times` and `at_most` are 1–100. A
  round starts only when the one before ended by `out`; a round that ends in an error ends the
  repeat by `error` ("round 2: …"). In the step's inputs and `until`, `var('round')` is the
  round (the one starting, for inputs; the one just ended, for `until`), and each round's run
  has it too. Every round's record goes into the step, in order. The shared step budget
  (§2.3) bounds a repeat as it does any run. Steps in one flow can also go round a circle
  (§2.3.1); a repeat is the way to loop over a whole other flow.
- **No rings, not too deep.** Flows that run each other in a ring are refused, naming the ring.
  At most **5** flows run one inside another below a run a trigger started, checked when a flow
  is checked and again when a step runs.

### 2.3 How a run goes

1. A trigger fires (§3). The mode decides whether a run starts; if not, that's a near-miss
   (`dropped`, §6).
2. The run puts one **token** on each wire leaving the trigger's `out`, in wire order.
3. A token arriving at a node runs it. The node picks its port(s); one token goes onto each wire
   from that port. An unwired port ends that token.
4. A node with several incoming wires runs once per token, except a `join`:
   - `first`: the first token of the run passes; later ones end there (the trace says so).
   - `all`: waits until a token has come in on **every** incoming wire, then passes one token.
     `timeout` fires the `timeout` port instead. If every other token of the run has ended and
     the join can never complete, it gives up at once through `timeout` — the trace names the
     path that didn't arrive. A second token on a wire that already has one waiting here (a
     circle before the join sent it) ends there, and the trace says so.
5. The run ends when no token is left: `completed`, or `error` if a token ended at an unwired
   `error` port, or `stopped` by a `stop` node. A run takes at most **256 steps**; the 257th ends
   it with `error` ("too many steps"), a guard against fan-out and circles gone round too often. A run
   and the runs its `run` steps start take at most **2,048 steps** together, for the same reason.
7. A token arriving at a `run` step starts the called run (§2.2.2) and waits there until it ends,
   or until its last round ends.
6. `restart` supersedes a run (outcome `superseded`); disabling, editing or removing the flow
   aborts it (`aborted`, with `disabled`, `changed` or `removed`); `cancel` from the page aborts it
   with `cancelled`. A run that is waiting carries on across a restart (§6.1).

Tokens run in a deterministic order: by time, then by the order they were created.

#### 2.3.1 Circles

A wire may go back to a step the run already passed, and the token runs that step again: a
circle. Nothing else changes: each time round is more steps in the same run, in the trace in the
order they ran, and the 256-step limit ends a run that goes round too often.

```json
"wires": [["motion", "start"], ["start", "on"], ["on", "lit"], ["lit", "off"], ["off", "dark"],
          ["dark", "count"], ["count", "more"], ["more:yes", "on"], ["more:no", "done"]]
```

Here `count` adds one to `var('count')` and `more` checks `var('count') < 3`: the light blinks
three times, then the run goes on to `done`.

- **A way out.** A circle should have a port, other than `error`, that leads out of it or to no
  wire (the path ends there), or a `stop`. Usually that's the other answer of a condition, or a
  wait's `timeout`. A circle with none is a warning: only the step limit would end it.
- **No joins in a circle.** A `join` lets a run's paths through once (§2.3, 4), so the second
  time round would end there. A join inside a circle is refused.
- **Variables.** "Set on every path" (§2.4) counts every way into a step, the wire coming back
  round the circle and each way in from outside it alike: a run can come in by any of them, and
  the first time round it hasn't come back yet. A variable a step further round sets is not yet
  set the first time, and reading it at the top of the circle is a problem.
- **Merges** (F4) work as before: two paths of one run that forked and meet inside a circle
  still need a join, and that join can't be in the circle, so put it before.

### 2.4 Variables

`set` writes a run variable; `var('name')` reads it. Every node that reads `var('x')` must be
reached only through paths that set `x` first; otherwise it's a problem on that node. A variable
is set with one type (bool, number or text) everywhere in the flow.

---

## 3. Triggers

Same meaning as rules.md §5, restated for what the engine watches:

- `state`: fires when the entity's typed value changes and matches `from`/`to` (either may be
  left out, and either may list several values: any one matches), only while available; `for`
  holds the match for that long before firing, resetting if the value leaves what `to` wants (or,
  with `from` alone, goes back to it) or the entity becomes unavailable. An entity that comes
  back available with the value it had (a device reconnecting, or every entity after Irori
  restarts, entities.md §4.6) starts a `for` again as if its value were new, so "no motion for
  15 minutes" still counts across a restart; a trigger without `for` doesn't fire. When the
  engine starts, a `for` whose entity already has the value it wants counts from that value's
  `last_changed`, since a device can come back before the engine is listening; a value that
  already lasted the whole `for` before then doesn't fire. On a numeric
  sensor, `above`/`below` fire instead when the reading crosses into that range (rules.md §5.1);
  with `for`, it has to stay in the range, and moving about inside it doesn't reset the timer.
- `startup`: fires once when the flow is armed after the engine starts.
- `time`: fires when the clock at home reads `at` (on the days in `weekday`, if any), or when a
  `cron` comes round. `sun`: fires at the event, moved by `offset`. Both need the home's time
  zone, and the sun its location as well, from `home.toml` (rules.md K13, config.md §3.9). Until
  then the flow is **unarmed**, with a reason that says where to set it.
  - The engine keeps each such trigger's next moment as a timer and winds it again after it
    fires, when the flows change, and when the home's place does. It never reads the clock
    itself, so a backtest replays the same moments on its virtual clock.
  - An engine that looks at the clock late (the machine slept, the process was paused) fires
    a missed time once, when it wakes, and works the next one out from then. It doesn't fire
    once for every occurrence it slept through. A backtest steps through each moment in turn,
    so it still shows every one.
  - Clocks going forward over a time skip it that day; going back over one fires it once, at the
    first (rules.md §5.2). A sun event that doesn't happen on a day is skipped.
  - The step's note says why it fired: "it's 07:00 on Friday", "30m before sunset (21:29)".
- `event`: accepted, but no protocol sends events to it, so it does not fire; a warning says so
  (rules.md open question 3, closed as not needed). Use a `state` trigger instead:
  - A button or a doorbell has an `event.*` entity. A `state` trigger on it fires on every
    report, including the same value again. This is true for `event.*` entities only.
  - A camera detection (motion, person, vehicle, animal) is a binary sensor. A `state` trigger
    on it with `to: true` fires when the sensor turns on. It does not fire when the sensor
    reports `true` again, or when it turns off.

Any trigger can also be fired by hand (§7).

---

## 4. Validation

| Layer | Where | Checks | On failure |
|---|---|---|---|
| 1. JSON Schema | `schemas/flow.schema.json` (generated) | Shapes, enums, ids, unknown fields, counts | File rejected; last good stays |
| 2. Rust types | `irori-flow-types` | Invariants the schema can't hold (rules.md §13.2 for the reused shapes); layout coordinates finite | File rejected; last good stays |
| 3. Graph + home | `irori-flows` | Below | File adopted, flow **unarmed**, problems listed per node |

Layer 3 graph checks:

- every wire's nodes exist; its port exists on that node; no duplicate wires;
- nothing wired into a trigger; at least one trigger;
- a circle (§2.3.1) holds no `join`; one with no way out other than `error` is a warning;
- every non-trigger node is reachable from a trigger (warning otherwise: "never runs");
- a `join` has at least two incoming wires; a `join` with `all` has a `timeout`;
- variables: set on every path before being read (§2.4), one type each; a callable flow's inputs
  and `round` are set on the paths from its `called` trigger, and no `set` there is named `round`;
  a repeating `run` step's inputs and `until` may read `round`, and a flow with one has no `set`
  named `round`;
- a callable flow has one `called` trigger, and a flow that isn't callable has none;
- **merge warning** (F4): a node, other than a `join`, reached by two paths of one run that
  forked at a port with several wires.

Layer 3 checks each `run` step against the other flows, as its flow's owner may run them
(§2.2.2): the flow is there and callable (another person's reads exactly as one that isn't
there); every input without a default is given, none is unknown, and each is of its kind, a
worked-out one typed like any expression; the flows don't run each other in a ring (named:
"a → b → a") or more than 5 deep; and the called flow has no errors of its own, as its owner has
the home, so a flow that can't run fails the flows that run it closed. A called flow that is
turned off is a warning: the step fails until it is turned on.

Layer 3 home checks reuse `irori-rules`: entities exist and are the right kind for `from`/`to`/`is`,
services fit the entity and its capabilities, expressions parse inside the allowed surface and
type-check, wait expressions read an entity and not the clock, time/sun gates.

They are made **as the flow's owner**. For a flow with an `owner` that is a regular user, the
home the checks read is the home narrowed to the rooms they have, so an entity outside them is
"no such entity" exactly as one that was never there is, and a flow that names one is unarmed.
Two more errors apply to them alone: a command to a kind whose commands need an owner (an
update: `EntityKind::commands_need_owner`, the one rule the page's command route also uses), and
a trigger that waits for an event, which is not about any one room. The checks run again whenever
the home or the people change ([access.md](access.md) §4).

Every problem has `node` (or `wire` index), `severity` (`error` or `warning`) and a sentence.
Errors unarm; warnings don't.

---

## 5. Versions

`version` = lowercase hex SHA-256 of the canonical JSON of the flow without `owner`, `enabled`,
`layout` and `groups`: keys sorted, no whitespace, `wires` sorted. Every save whose version is new
keeps a snapshot (definition + layout at the time) and who saved it, when a regular user did. Runs record their version and the page draws them on
that snapshot. Restoring a version saves its snapshot as the current file.

---

## 6. Traces and near-misses

A **run record**:

| Field | |
|---|---|
| `run_id` | ULID, also the context `run_id` of every call it makes |
| `flow_id`, `version` | |
| `trigger` | Node id |
| `cause` | The context id of the state change that fired it, if any |
| `test` | absent, `live` or `dry` (§7) |
| `started_at`, `finished_at` | |
| `outcome` | `completed` \| `error` \| `stopped` \| `superseded` \| `aborted` (with `reason`) |
| `ended_at` | The nodes (and ports) its tokens ended at: the one-line summary ("ended at dark → no") |
| `steps` | In order: `seq`, `node`, `token`, `via` (the wire it came in on), `at`, `port`, `reads` (`entity_id`, `availability`, `value`, and `field` when it read one of the entity's other values), and per node kind: the expression and its result or error, the call and its answer, the wait's end (`matched` / `timeout` / `gave_up`), a join's arrivals, and for a `run` step `called`: the record of each run it started, as far as each got |
| `inputs` | For a run of a callable flow: its inputs, defaults filled in |
| `round` | For a round of a repeating `run` step: which round, from 1. Absent otherwise |

A **near-miss**: `at`, `flow_id`, `version`, `node`, `kind`, a sentence, and the reads.
Deliberately narrow, so the log keeps the few that matter:

| `kind` | When |
|---|---|
| `dropped` | The mode refused a firing (`single` busy, queue full, parallel max) |
| `hold_reset` | A trigger's `for` was counting and the value changed back |
| `unavailable` | A watched entity became unavailable or unknown, so its trigger can't fire |
| `same_value` | The entity reported again with the value it already had, so a `to` trigger didn't fire |
| `missed` | Irori fell behind and the engine wasn't sent some events, so a trigger watching an entity may have missed a change (a motion pulse, a door opened and closed). One per flow each time, at its first such trigger, naming every entity its triggers watch |

Ordinary non-matching changes (`on → off` for a `to: true` trigger) aren't near-misses. They're on
the "why didn't it fire?" timeline, which the page builds from the watched entities' history.

The extension keeps the last **200 runs** and **100 near-misses** per flow, as JSON Lines in its
private state directory. The runs in progress are kept there too, in `running.json` (§6.1).

### 6.1 Across a restart

A run that is waiting (at a `delay`, a `wait` or a `join`) carries on after Irori or
the extension restarts: an update, Settings → Restart, the supervisor bringing a crashed
extension back, or the power coming back.

- **Kept as it goes.** `running.json` holds each run in progress: its record so far, where each
  path is, its variables, and the moments it waits for, as wall-clock times. It's rewritten
  whenever a run starts, ends or takes a step, not when a wait only reads the home again, and
  before a call goes out. It's synced to the disk (the file, then its folder) only when a run
  in it is waiting, or waited and is now calling, so flows that never wait never sync; each
  sync costs a write to an SD card, so a home whose waits take a step every few seconds writes
  that often. If the file can't be written, a call from a run kept waiting isn't sent: the step
  fails, saying the progress couldn't be saved, since the file still shows the run before the
  call and a restart would make it again. No run in progress, no file. Nothing is written to
  `irori.db`, and nothing is written at a start until the runs kept are taken back.
- **A stop.** A stop with warning ends only the runs with a call under way (`aborted`,
  `shutdown`); the rest stay in the file. A stop without warning leaves the file as last kept.
- **The next start** takes the runs back after arming the flows and before `startup` triggers
  fire. In this order:
  1. The flow has to be there, on and at the same version. Otherwise the run ends `aborted` as
     `removed`, `disabled` or `changed`, and the step it was on says the flow changed while
     Irori was stopped. A flow that is the same but can't arm yet (an owner's access or the
     home not read yet) is waited for with the home, below; if it still can't arm after 2
     minutes, the run ends `interrupted`, naming why.
  2. A run caught with a call under way ends `interrupted`. Whether the call happened can't be
     known, and **a step that ran is never run again**.
  3. A run whose earliest deadline passed more than **1 hour** before the start ends `aborted`
     as `overdue`. Its step says what was due, when, and how late it would have been.
  4. Every other run goes on with the same run id and record. Each step it was on says
     "resumed after a restart". A delay ends at the moment it always would have. A `wait`'s
     `for` counts again from the start, as a trigger's `for` does (§3): whether it held while
     Irori was stopped can't be known.
- **Late, but not into an empty home.** Irori brings the home back unavailable and the
  extensions describe it again one by one (entities.md §4.6). A resumed run waits, at most
  **2 minutes**, for every entity its flow names to be available. Then a `wait` looks at the
  home once more, so what it waits for wins over a timeout that ran out while Irori was stopped,
  and whatever fell due goes on, its step stamped with when it really did. The 1-hour limit is
  checked again when a resumed step falls due: a board with no battery clock can start with
  the wrong time and only learn the right one later, and a step that turns out more than an
  hour late then ends the run `overdue` too.
- **One run per restart.** A firing that only the restart caused doesn't start a new run while
  a resumed run of the same flow is in progress, whatever the flow's mode: a `startup` trigger,
  and a trigger's `for` that counted again because its entity came back with the value it had
  (§3). It's recorded as a near miss instead. Otherwise "the door open for 5 minutes turns the
  light on, and off when it closes" would, in `restart` mode, replace the resumed run with one
  that turns the light on again, and in `parallel` or `queued` mode run twice. A real change
  of value starts a run as usual.
- **A run and the runs it called go together.** A called run is kept beside its caller, and
  waiting for it counts as waiting. At the next start they go on together, or end together if
  any of them can't (each record saying why, the called ones inside their callers' steps). They
  also settle together: none goes on until every one of them has its entities back (or the 2
  minutes are up), and if any still can't arm by then, they all end `interrupted`. If a called
  run ends meanwhile (its flow is turned off), its caller takes `error` only once the rest have
  settled. A run
  waiting for a called run that isn't in the file ends `interrupted` too. A stop with warning
  that finds any of them calling ends them all.
- A file from before runs could be resumed holds the records alone: those runs end `interrupted`.
  A file that doesn't read is set aside as `running.json.unreadable`, and the extension starts
  without it.
- Not kept: firings waiting their turn in a `queued` flow, and a trigger's `for` (it starts again
  when its entity comes back, §3).

---

## 7. Testing and backtest

**Fire a trigger** (`test { flow, trigger, dry, overrides, inputs }`):

- *Live* (`dry: false`): the saved, armed flow runs for real from that trigger, as if it fired
  now. The mode applies. The run is marked `test: live`.
- *Dry* (`dry: true`): a throw-away engine runs the **draft** (saved or not) from that trigger
  against a snapshot of current states with `overrides` applied (`{ "sensor.x": 20 }`). Calls
  are recorded, not sent. Time fast-forwards through delays and waits. Nothing changes during a
  dry run, so a wait whose condition doesn't already hold ends in `timeout`, and the result says
  that it *assumed nothing changed* — "light off after 10m" there is not a prediction. The flows
  its `run` steps reach run dry with it, as they are saved, from their `called` trigger only.
  Their other triggers don't fire, but a `join` still counts the wires from them, as it does live.
- A callable flow fired at its `called` trigger, live or dry, takes `inputs` (name → value), as a
  `run` step gives them.

**Backtest** (`backtest { flow }`): replays the last day of history of every entity the draft
watches through a throw-away engine, in the order of the states' own timestamps, and returns the
runs it would have made. Next to them, the runs the saved flow actually made in that window. The
answer names the window it really covered: the core keeps at most 2,000 changes per entity, so a
chatty sensor may cover less than a day. Calls in a backtest don't feed back into state (the
history already holds what really happened). The flows its `run` steps reach run as called runs,
and their entities' history is replayed too. A backtest that finds more runs than one answer can
carry (8 MiB, `docs/specs/protocols.md` Framing; thousands of runs) answers with an error saying
it was too large, and the engine and its flows carry on; the timeline does the same.

---

## 8. The extension's methods

What the page calls through the bridge's `rpc`. Each is asked **as someone**: the shell puts who
on the question (`caller`, [automations.md](automations.md) §B2), and the page cannot. An owner
asks about every flow. A regular user asks about their own: another person's flow, or the home's,
answers as "there's no flow" (`flows.save` over another's id says the id is taken), `flows.list`
holds only theirs, and what they can read, test and back-test is what they can see. Every method
says what it is about, and a test fails for one that does not. The assistant calls `flow.source` and `flows.propose` the same way; a suggestion is drawn on the open canvas and not written until Save.

| Method | Params | Answer |
|---|---|---|
| `flows.list` | — | Each flow: id, name, enabled, armed, problems count, last run, near-miss count, `callable` (what it takes, for a `run` step to offer), and for an owner whose each is (`owner`). In a home with Home Assistant (as `home_assistant.automations` says), `home_assistant: true`, so the page offers its automations and lists flows by who runs them; a home without it is answered as before. There an owner also gets `also_controlled_by` on a flow that acts on a device some of Home Assistant's automations act on: their names (below) |
| `flows.get` | `id` | Definition, version, problems |
| `flows.validate` | `flow` | Problems |
| `flow.source` | `id` | The saved flow for the assistant to read and rewrite: the definition without `layout`, `groups` or `enabled`. Missing flow is an error. The core never opens the file |
| `flows.propose` | `id` (optional), `flow` | Checks a suggestion and hands back the flow to draw (`ok`, `flow`, `problems`), or `ok: false` and `problems` with no flow. `id` is this chat's flow. Without `id` the flow is a new one the editor has not saved: nothing is kept from a saved flow, nodes are laid out left to right along their wires, and the editor names it on Save. It is filled in when the suggestion omits it, and a different id is refused. `layout`, `groups` and `enabled` on the suggestion are ignored: the saved on/off switch is kept, positions of nodes that remain are kept, a new node is placed to the right of the rightmost, and group names whose nodes remain are kept. An error refuses it. A warning comes back with the flow. Nothing is written and nothing is armed |
| `flows.save` | `flow` | Version, problems. Writes the file atomically. The flow's `owner` is the asking regular user's if it is new; a flow that is there keeps its owner whoever saves it |
| `flows.enable` | `id`, `enabled`, `hand_over`? | For a flow with a twin, one brought over from a Home Assistant automation (owner only): turning it on needs `hand_over: true`, sent once the page has warned the owner; its twin is switched off in Home Assistant first (`{ switched_off }`, or `{ already_off: true }` for one the owner had switched off there, which is left alone), and if Home Assistant refuses or can't be reached the flow stays off and the error says why. Turning it off saves it off, then asks for the twin back: `{ home_assistant_waiting }` says why that is still to happen, when it is |
| `flows.delete` | `id` | For a flow with a twin, as turning it off: deleted, then its twin asked back |
| `versions.list` / `versions.get` / `versions.restore` | `id`, `version` | |
| `runs.list` | `id` | Run summaries, newest first |
| `runs.get` | `run_id` | The run record |
| `runs.active` | `id?` | Runs in progress, each with where its tokens are and until when they wait |
| `runs.cancel` | `run_id` | |
| `nearmiss.list` | `id` | |
| `timeline` | `id`, `from`, `to` | Watched entities' changes, near-misses and runs in the window |
| `test` | §7 | The run record |
| `backtest` | §7 | Would-be runs, actual runs, covered window |
| `clock.next` | `trigger` | For a `time` or `sun` trigger as it stands in the form: when it next fires (`next`, and `spoken`: "tomorrow at 06:52"), the home's `time_zone` and whether it has a `location`, the time at home `now`, and today's `sun` (each event as `HH:MM`, only those that happen today). Read-only. The page asks rather than working it out, so the zone and the sun are read in one place |
| `clock.holds` | `conditions`: `time` and `sun` conditions | For each, whether it holds right now (`holds`), or `why` that can't be told (no time zone, no location, no sunset at home today, or a window that isn't well formed). With the home's `time_zone`, `location`, `now` and today's `sun`, as `clock.next`. Read-only. It is what colours a window's dot on the canvas, so the dot and a run read the same clock |
| `live` | `id`, `after?` | What the canvas plays while the flow is open: runs finished and near-misses since `after` (none without it; at most 5 each, oldest first), the triggers holding a `for` and when they'd fire, and `now` to ask with next time |
| `tests.get` / `tests.save` | `id`, `settings` | How the page last set up a test of this flow (up to 16 KB, kept as given), so it runs again the same way. Deleted with the flow |
| `home_assistant.automations` | — | Owner only, and only in a home with Home Assistant: its extension answered when last looked for (about every 30 seconds, without asking Home Assistant), or its devices are in the home. Its devices needn't be added first. Home Assistant's own automations, read through the Home Assistant extension ([protocols.md](protocols.md) §5.5): each `entity_id`, `name`, `on` (in Home Assistant), `readable` (whether Home Assistant keeps a setup of it to read; one written in YAML without an `id` has none), and `flow` when one was brought over from it; its `scripts`, each said the same way (`on` while it runs; none with a Home Assistant extension from before 0.10.0); and `switched_off`, what Irori switched off there (each `entity_id`, `name`, `flow` while its flow is on, and `waiting` while it's waiting to be switched back on). Read beside the engine's loop, so flows keep running meanwhile. Reading changes nothing; a twin on the list whose flow is off or gone is asked back |
| `home_assistant.restore` | `entity_id` | Owner only. Turns off every flow that is that automation's twin, then asks for the automation back on in Home Assistant. `{ turned_off, home_assistant_waiting? }` |
| `home_assistant.forget` | `entity_id` | Owner only. Takes it off the Home Assistant extension's list without touching Home Assistant: for one the owner switched back on there themselves |
| `home_assistant.check` | `entity_id` | Owner only, as above. Translates that automation or script as `home_assistant.bring_over` would, and writes nothing, in Irori or in Home Assistant. `{ entity_id, status, reasons, entities, notes?, flow? }`. `status`: `added` (a flow was brought over from it before, `flow`), `ready` (it would come over as it is), `needs_devices` (once the devices it uses are added), `refused` (a part can't be said as a flow yet, or the flow couldn't run in this home) or `unreadable` (no setup to read). Each of `reasons` is `{ why, device? }`: `device` says that it only needs a device added. `notes`, for one that is `ready`, are what would work differently in the flow. Each of `entities` is one of Home Assistant's entities it names, those of the scripts it runs among them: `{ home_assistant, match, entity? }`, `match` being `matched` (with the Irori `entity`, or for a script the id of its flow), `needs_device` or `not_imported`. The list of automations and scripts is read at most every 10 seconds for this and for `home_assistant.bring_over`; the setups are read each time. The page's **Check all** asks this of every automation and script in turn and reports how many stand each way, the reasons seen most often, and every entity they name, grouped as not imported, waiting for its device, and matched, each with how many use it |
| `home_assistant.bring_over` | `entity_id` | Owner only, as above. Reads that automation's or script's setup and translates it into a flow (below), an automation's switched off, with `home_assistant` set: `{ flow, scripts?, notes? }`, or `{ flow, already: true }` when one was brought over before. The scripts it runs that aren't flows yet are brought over with it (`scripts`, their flows' ids): all of them are saved, or none. When any part can't be said as a flow, or the flow couldn't run in this home, nothing is written: `{ untranslatable: [why, …] }`. When the only thing in the way is that devices it uses aren't added yet (found by the Home Assistant extension, and held), nothing is written either, and the answer says which: `{ needs_devices: { protocol: "homeassistant", entities: [unique_id, …] } }`. The page asks the shell to add them (`add_devices`, [automations.md](automations.md) §B4), which asks the owner, then asks again. "Add all" asks about every one's devices once. Nothing in Home Assistant changes: its automation keeps running |

**Handing an automation over** (issue #199). The one thing Irori changes in Home Assistant, by
the owner's choice: when they turn on a flow brought over, after a warning that names the
automation, the Home Assistant extension switches that one automation off
(`automation.turn_off`), so the two don't both run. The warning offers **Replay the last 24 hours** first: a
`backtest` of the saved flow (§7), said in one sentence (how many times it would have run and
how many commands it would have sent, over the window history really covers), with each run in
the flow's Backtest tab. Nothing is sent and nothing in Home Assistant changes. Turning the flow off, deleting it, Restore,
or removing the Home Assistant extension switches it back on (`automation.turn_on`); one the
owner had switched off in Home Assistant before is never touched. The Home Assistant extension
keeps the list of what it switched off in its store, so it survives restarts, and switches back
on what it still owes each time it connects. **If Irori is stopped while a flow is on, its
automation stays off in Home Assistant until Irori is back.** A flow file edited by hand to turn
such a flow on isn't handed over: it runs beside Home Assistant's until turned off and on again.
Turning a flow on always reads the automation's state first, even one already on the list, and
the Home Assistant extension finishes reading and switching well inside the core's 20 s for an
answer (a read slower than 8 s switches nothing), so the page is never told "not switched off"
about one that then goes off. When Automations first sees the Home Assistant extension, after a
failed hand-over, and when the list is opened, any twin on the list whose flow is off or gone is
asked back. A removal that can't switch every twin back on is refused, and the ones switched on
for flows still on are switched off again; the owner can uninstall it anyway, and the ones named
stay off in Home Assistant. A stored list that can't be read is left as it is: nothing is
switched off, and the extension is removed only if the owner uninstalls it anyway.

**A flow and a Home Assistant automation on the same device** (issue #224). Both run, so one can
undo what the other does. For an owner, `flows.get`, `flows.validate`, `flows.save` and
`versions.restore` add a warning to `problems` on each `call` step whose device an automation that
is on in Home Assistant also acts on, naming it; `flows.list` names them in `also_controlled_by`,
apart from the problems count. It never stops a flow, isn't in what `flows.propose` or `flow.brief`
says, and switches nothing off. The match is by device, or by entity for one with no device; a
device reached by one of Irori's own extensions is matched through its copy (`copies`,
[automations.md](automations.md) §B2), and a group or a scene by what it holds. A flow's own twin isn't counted, a flow brought over that is
off gets none, and a flow that runs another is warned about in that other flow. What the
automations act on is asked of the Home Assistant extension (`automations.acting`, only reads) once
it is first seen, and then when the page asks about flows and the last answer is over a minute old;
what was known stays for an automation it gives no answer about (`unread`), and a home without that
extension is never asked. A regular user isn't told, as the names say what is
in the rest of the home. Not seen: a target worked out by a template, what a script the
automation runs does, and what an integration's own action on a device, area, floor or label does
to another integration's entities.

**Bringing a Home Assistant automation over** (issue #198). All or nothing: half an automation
would run differently from the whole one Home Assistant keeps running. What translates:

- **Triggers**, each its own trigger node: `state` (with `to`, `from`, `for`; on/off and
  home/not_home become `true`/`false`), `numeric_state` (`above`, `below`, `for`), `time` (`at` a
  time of day, `weekday`), `sun` (sunrise, sunset, `offset`), `time_pattern` on whole minutes (as a
  cron), Home Assistant starting (`startup`), and device triggers that say an entity turned on or
  off. A binary sensor's types are read from Home Assistant's own pairs, not guessed from their
  names: a lock sensor is on when *unlocked*, so `locked` is its turned-off type. A type not in
  them is refused. A button or doorbell (Home Assistant's `event` entity): a `state` trigger on
  its `event_type` attribute becomes a trigger with that `to` (it fires on every such press,
  also a second one of the same type in a row, where Home Assistant's attribute trigger fires
  only when the type changes), and one on any change (with
  `not_from`/`not_to` naming only `unavailable` and `unknown`, if any) a trigger on every press;
  a trigger on its state itself, which is a time, is refused. A condition on it is refused, as a
  flow's is.
- **Conditions**, gates one after another: `state`, `numeric_state` (as `num()` expressions),
  `time`, `sun`, `and`/`or`/`not`, and device conditions `is_on`/`is_off`. A `sun` condition with
  both `after` and `before` becomes both, as in Home Assistant (`after: sunset, before: sunrise`
  never holds there, so it doesn't here either), not one window over the night.
- **Actions**, in order: a service call on named entities (`homeassistant.turn_on` and the like take
  the entity's own kind), each entity its own call, with its settings checked as a flow's are;
  `continue_on_error` wires a call's `error` port on too, and is refused on a step that holds other
  steps (`choose`, `if`, `parallel`, `sequence`, `repeat`); device actions `turn_on`, `turn_off` and
  `toggle`; `scene`; `delay`; a `condition` step; `stop`. `choose` becomes a `switch` (each option a
  case, its conditions all of them; `default` after `else`, or `else` straight on without one), `if`
  a `gate` (`then` after `yes`, `else` after `no`, or `no` straight on), and the paths meet again at
  the step after (F4). `parallel` starts every branch at once and waits for all of them at a `join`
  (`all`, with a 7-day timeout whose port is not wired; a branch that splits meets itself at a
  `join` `first` before it). A branch that ends the automation (a wait with `continue_on_timeout:
  false` that times out, a call that fails) leaves the join to give up, so the run ends there once
  the other branches are done, as in Home Assistant. A `condition` or `stop` inside a branch is
  refused, as whether the other branches go on differs. `sequence` reads its steps in place. A
  `condition` step that does not hold inside a `choose` option, an `if` branch or a `sequence` ends
  only those steps: its `no` goes on to the step after the block. Elsewhere it ends the run.
  Variables with a fixed value (a number, true or false, text), the automation's own and a
  `variables` step's, become `set` steps, the automation's right after its triggers. One worked out
  by a template is refused in a step and left out of the automation's own. A setting the import
  doesn't know beside an action (a device action's brightness, say) refuses the automation rather
  than being left out; `data` and the older `data_template` are merged as Home Assistant does, and
  one setting given in both is refused. A number a template works out in a call's settings
  (`brightness_pct: "{{ level }}"`) becomes an expression. A light Home Assistant shows from a
  switch only turns on and off, so a brightness or colour set on it, which does nothing there, is
  left out with a note, one a template works out included.
- **`repeat`**, as steps that go round a circle (§2.3.1) in the same flow, so a `stop` inside ends
  the whole run and variables carry on. A `set` starts the count (`repeat_1` to 0), another adds 1
  as each round starts, the steps follow, and a `gate` sends the run back or on: `count` and `until`
  are checked after a round, `while` before each. A `count` a template works out is kept in a
  variable first (`times_1`) and checked before each round. `repeat.index` is that variable and
  `repeat.first` whether it is 1. A `condition` step that does not hold ends only that round.
  Refused: `for_each`; `parallel` with more than one branch inside, as a circle holds no `join`; and
  a `count` whose rounds cannot fit in the 256 steps of one run (§9), counting the flow's own steps
  and not those of the scripts it runs, which count towards the limit of all its runs together. When
  the number of rounds is not known beforehand, a note says about how many fit; a run that reaches
  the limit ends with an error. An `until` that cannot be worked out (its sensor is unavailable)
  goes round again here and ends the repeat in Home Assistant.
- **Scripts**, as callable flows (§2.2.1), on from the start, since nothing starts one but a flow
  that runs it or a test. A script can be brought over on its own; those an automation runs, and
  those they run, come over with it. One that is a flow already is run as that flow is, changes to
  it included, with a note if it is off. Each of its `fields` is an input: a number or a boolean by
  its selector or by how it is used, else text. The `default` of a field only fills in Home
  Assistant's form and is not used when the script runs, so it is not used here either; an input's
  default is the script's own variable of the same name, or the value of `| default(…)` where the
  field is read, if every place says the same one. A field with neither must be given by the caller,
  unless nothing reads it. `script.<name>` becomes a `run` step in line, which waits for the script
  to end; `script.turn_on` a `run` step on a side path, as it does not wait. The caller's run still
  lasts until that script ends, so a trigger in that time follows its mode (`single` ignores it),
  where Home Assistant's automation has ended; a note says so. Its values are fixed ones or numbers
  from a template. A script renamed in Home Assistant is found by its key, and only by it. Refused: scripts that run
  each other in a ring; a script made from a blueprint; `script.turn_off`, `script.toggle` and
  `response_variable`; a value that is not one of the script's fields, or is given to
  `script.turn_on` outside `variables`; a script in `restart` or
  `queued` mode whose steps take time, as each call here is a run of its own; and `script.turn_on`
  of a script that takes time where the caller would wait for it too (inside a script), or of one
  that takes time or calls a device where the caller would stop it (before a `stop`, or in `restart`
  mode). A `single` script called again while it runs starts a second run here; a note says so for
  one that takes time.
- **Templates, a narrow part of them**: a template condition (written out, or as a text on its own)
  becomes an `expr` condition, and a `wait_template` a `wait` on that expression (its `timeout`, or
  7 days without one; `continue_on_timeout: false` wires only `matched`). Only a template that is
  one `{{ … }}` made of numbers, quoted text, `true`/`false`; `states('…') | float` (as `num()`);
  `states('…')` compared with `==` to a state, and `is_state('…', state or [states])` (each state as
  a state condition reads it: `on()`, `num() ==` or `text() ==`; not for an `event` entity, whose
  state in Home Assistant is a time); `now().hour` and `now().minute`; a variable set to a fixed
  value (`var()`); `and`, `or`, `not`, comparisons, `+ - * /` and parentheses. Refused: a default
  for an unavailable entity (`float(0)`) and `not`, `!=` or a comparison with true or false on what
  an entity reports, since while it is unavailable Home Assistant's would hold and Irori's would not
  (rules.md K5); `or` after an entity's number, since while it is unavailable Home Assistant's
  template fails and Irori's would go on to the other side; `/` by anything but a number other than
  0; `int`, which drops the fraction, but in a `repeat`'s `count`; `trigger.*`, `states.x.y`, `{% …
  %}`, other functions and filters. In a script, a field on its own, or with `| default(…)` and a
  fixed value. A template trigger, and a template anywhere else but the numbers above, is still
  refused.
- **Its mode**: `single`, `restart`, and `queued`/`parallel` up to 32.
- All the questions to Home Assistant for one of them, its scripts included, have 25 seconds, and
  nothing is saved later than 28 seconds after the page asked: the page waits 30, so a flow isn't
  made after the page was told it wasn't.
- `not_home` is refused: it means outside every one of Home Assistant's zones, and Irori only
  knows home or away, so it would match more. `home` comes over.
- Entities are found through what the Home Assistant extension brought over. One it didn't bring
  is said as such. One whose device isn't added yet is said as such when something else is in the
  way too; when it's all that is, the answer is `needs_devices` (above).

Not yet: automations and scripts made from a blueprint, `repeat` over a list (`for_each`), templates
beyond the part above, `wait_for_trigger`, events on Home Assistant's event bus (`event` triggers),
calls on a whole area or device, triggers and conditions on attributes (but a button's
`event_type`), and a state condition's `for`. Parts switched off in Home Assistant are left out, as
they do nothing there either; one whose `enabled` is a template is refused. When a part can't come
over, the steps inside it (both branches of an `if`, every option of a `choose`, the body of a
`repeat`) are still read, so that a check names every reason and entity.

---

## 9. Limits

128 nodes, 512 wires, 16 switch cases, 256 steps per run, 2,048 steps for a run and the runs it
calls together, flows 5 deep, 16 inputs, 100 rounds of a repeat, `queued`/`parallel` max 32,
expressions 512 characters, durations 1 ms – 7 days (rules.md §4.3).

## 10. Not in this spec

Custom protocol services; events from protocols; backtests longer
than a day (C18). The shell tells a page the home changed (`docs/specs/automations.md` §B4).
