# Spec: the energy dashboard

Status: **proposed** (issue #155). Nothing in this document is built.

A dashboard that shows where the home's electricity comes from and where it goes: solar, grid,
battery, car and appliances, now and over a day, week, month and year. It also shows how much of
the solar was used at home, by hour of day, week, month and quarter (#120).

It is an official extension, `energy`, that contains one dashboard. Irori itself learns nothing
about energy. It gains five general abilities (§5) that any extension or dashboard can use. A
sixth, for readings that arrive late, can follow (§6).

![The energy dashboard at desktop width](../screenshots/energy-design/desktop.png)

*A mockup with simulated numbers. [The same at phone
width](../screenshots/energy-design/phone.png).*

## 1. Decisions

Made by the maintainer:

| Question | Decision |
|---|---|
| Where the view lives | A dashboard, offered as an extension like any other. Not a page built into Irori |
| A user's own energy dashboard | Made with AI, like any other dashboard ([dashboards.md](dashboards.md) §8a) |
| Which sensor is solar, grid or battery | Chosen in the extension's settings |
| Money | In the first version. Prices are in the extension's settings |

Everything else here is a proposal. The open questions are in §9.

**Why not an `app` page.** An extension can already ship a page of its own
([automations.md](automations.md) §B3). That page is for owners only, unless the extension is
trusted to limit regular users itself, and its bridge reads one day of history. A dashboard already
has the people who may open it, a list of the entities it may read, and hourly history.

## 2. What it shows

From top to bottom. At phone width the order is the same, in one column.

| Part | Content |
|---|---|
| **Now** | Power from solar, battery and grid to the home, car, battery and grid, with the age of the oldest reading |
| **Totals** | A day, week, month or year, with buttons to go back. One sentence, the kWh figures, the cost, and a chart. Above the line: what the home used, from solar, battery and grid. Below it: solar stored and solar exported |
| **Where the solar went** | Used directly, stored, exported. By hour of day (a year or one quarter), week, month or quarter |
| **Exported and imported, by hour of day** | An average day, and how much of the import could have been covered by solar exported on the same day. The page says that this is an upper limit |
| **What used it** | The car and each appliance, split into solar, battery and grid. The rest is a row named "Not measured" |

Rules for all of them:

- A percentage is shown with its kWh. It is a sum divided by a sum, never an average of
  percentages. It is left out when almost no solar was made.
- **Solar stored in the battery is never merged into another figure without saying so.** A chart of
  solar shows it as its own part, in the hour it was made. A chart of home use shows it as battery,
  in the hour it was used. Where one figure is needed, it is called "not exported".
- Missing data is shown as missing, never as zero ("Data for 21 of 24 hours").
- Each chart has a table with the same numbers.
- The page shows costs. It does not say that using solar at home is better than exporting it: with
  some feed-in tariffs, exporting pays more.
- Solar, battery and grid keep the same three colours everywhere. A part that has no sensor (no
  battery, no car) is left out.

## 3. Settings

### 3.1 Sensors

| Setting | Sensor | Needed |
|---|---|---|
| Solar made | energy | For the solar parts |
| Imported from the grid | energy | Yes |
| Exported to the grid | energy | With solar |
| Battery charged, battery discharged | energy, one each | With a battery |
| Car | energy | No |
| Appliances | a list of energy sensors | No |
| Solar power, grid power, battery power | power | For **Now** only |
| Car power | power | No |
| Battery level | battery, % | No |

- An energy sensor is a counter in Wh, kWh or MWh (`state_class` of `total` or `total_increasing`).
  A counter that restarts every day works.
- Grid power is positive while importing, and battery power is positive while discharging. Each has
  a switch to reverse it.
- **Solar, grid and battery should come from one device** when it measures all three. Home use is
  worked out from them, so meters read at different times give false peaks. The settings page says
  so when they are on different devices.
- There is no setting for home use. Using the worked-out value means that the parts always add up.
- An appliance behind another measured one (a plug on a measured circuit) would be counted twice.
  In the first version the help text says to choose only one of them.

### 3.2 Prices

A list of rows. Without any, the dashboard shows kWh only.

| Column | Example |
|---|---|
| Kind | import, or export |
| Price per kWh | 36 |
| From date | 2026-01-01 |
| From hour, to hour | 1, 6. Empty means all day |

- All rows of one kind with the same date are one plan. A day uses the plan with the latest date
  that isn't after it, and nothing from older plans. So a new plan is entered complete, and it does
  not change the cost of past months.
- Within a plan, a row with hours wins over a row for all day. An hour with no price has no cost,
  and the page says so. A range may pass midnight (23 to 7).
- The currency is a separate setting.
- Not in the first version: a fixed monthly charge, prices that rise with monthly use, prices for
  weekdays, and prices that change more than once an hour. The page says "energy cost", not "bill".

## 4. How the numbers are worked out

### 4.1 One hour

Irori keeps hourly totals for good by default ([config.md](config.md), `[recorder]`), so the hour
is the unit. Five values are measured, in kWh: solar `S`, import `I`, export `E`, battery charged
`C` and battery discharged `D`. A part without a sensor is 0.

```
home use            H  = S + I + D − E − C

solar exported      Es = min(E, S)           battery exported    Eb = E − Es
solar used directly Sh = min(S − Es, H)      solar stored        Sb = S − Es − Sh
battery to home     Bh = min(D − Eb, H − Sh)
grid to home        Gh = H − Sh − Bh         grid stored         Gb = I − Gh
```

Solar goes to the home first, then to the battery. The measured values are never changed: only the
split between them is worked out. The parts add up to the measured values in every hour where `H ≥
0` and `E ≤ S + D`. In an hour when the battery both charges and discharges, `C` can be more than
`Sb + Gb`. The difference went in and out of the battery and is left out of the split.

An hour that doesn't meet the conditions has readings that disagree. Up to 0.05 kWh is treated as
rounding. Beyond that, its measured totals count, its split is not worked out, and the page says
how many hours that was.

### 4.2 What is in the battery

Grid energy stored in the battery stays grid energy, so charging at night does not raise the share
the home supplied itself.

- The dashboard keeps two amounts, solar and grid. `Sb` and `Gb` add to them. Discharging takes
  from both in proportion.
- A battery gives back less than it took. What goes in is multiplied by discharged ÷ charged over
  the 30 days before the month, kept between 0.7 and 1, so that the amounts don't grow without end.
  It is 0.9 when those days have less than 20 days of readings. It is fixed for the month, so past
  days don't change as the month goes on.
- **A calendar month is always worked out whole**, starting 7 days earlier with a battery of
  unknown content. A day, week or year shows hours from those same months. So a day has the same
  numbers in every view.

The seven days exist to replace the unknown content. A battery that isn't used for a week still has
unknown content, and it is counted as grid energy.

### 4.3 The figures

| Figure | Is |
|---|---|
| Not exported | `(S − Es) ÷ S` |
| Self-sufficient | `(Sh + the solar part of Bh) ÷ H` |
| An appliance's solar, battery and grid | Its kWh in the hour, in the same proportions as the home's |
| Not measured | `H` less the car and the appliances. Never below 0 |
| Could have been covered | For each day, the smaller of `Es` and `I`, added up |
| Cost | For each hour, `I` × the import price − `E` × the export price |

An hour belongs to the day and the price it has on the home's clock. On the days the clock changes,
there are 23 or 25 hours.

## 5. What Irori needs first

None of these is about energy. Each can be its own PR.

### 5.1 A dashboard in an extension

`contributes.dashboard` is reserved today and ignored with a warning
([extensions.md](extensions.md) §6.2).

```toml
[[contributes.dashboard]]
path = "dashboard"      # a folder with dashboard.toml and the page
```

- The folder has the format of [dashboards.md](dashboards.md) §2, and the same limits. `people` in
  it is refused: an extension doesn't decide who may open it.
- At most one per extension. It may come alone, with no process.
- It is listed with the other dashboards, under the extension's id. It is read-only: **Ask**,
  **Edit** and versions are not offered, and **Settings** opens the extension's settings. An update
  replaces it and an uninstall removes it.
- The owner chooses who may open it, in **Details**, as for any dashboard. Irori keeps that choice
  in the config folder, outside the package, so an update doesn't lose it.
- Saving settings checks their names today, not their values: the extension's process checks those
  when it starts. With no process, Irori has to check the values against `config_schema` before it
  saves them.
- An id already used by a dashboard in the config folder is refused at install, with the reason.

### 5.2 A sensor picker in extension settings

The settings form has text, numbers, switches, choices, secrets and comma-separated lists. An
entity id has to be typed today. A new string format gives a list to choose from:

```json
"solar_energy": {
  "type": "string",
  "format": "entity",
  "x-irori-entity": { "kind": "sensor", "device_class": ["energy"], "state_class": ["total", "total_increasing"] }
}
```

- An array of these is a list of entities.
- The picker shows each entity's name, device, area and current value.
- It can suggest, and the owner confirms. The suggestion comes from words in the schema that are
  matched against entity names, so Irori needs no list of energy devices.
- An entity that is gone is shown as gone, not silently removed.
- A choice can be cleared. The form can't set a saved field back to empty today, and an owner who
  sells the car has to be able to.

### 5.3 Rows in extension settings

An array of flat objects is drawn as a table with **Add** and **Remove**. Prices need it, because
each has a start date. The form has no such field today.

### 5.4 Settings in a dashboard

For a dashboard from an extension only. Two additions to `irori.js`:

```ts
const settings = await irori.settings();   // that extension's settings, without its secrets
irori.on("settings", (settings) => …);
```

**Everyone who may open the dashboard can read these settings**, regular users included. Settings
can hold more than sensors and prices, such as addresses or account names. So only settings whose
schema says `"x-irori-dashboard": true` are given to the page. A secret never is, whatever its
schema says.

The page may read the entities chosen in `"format": "entity"` settings, in addition to those its
`dashboard.toml` names. The server works out that list. The energy dashboard names none itself, so
it reads the chosen sensors and nothing else.

A person with only some rooms still sees only their own entities. If one of the sensors in §3.1 is
not among them, the page says so, and doesn't show a total that leaves it out.

### 5.5 Totals for several sensors

`irori.summary` reads one entity, from a start until now, 9,000 hours at most. A year with ten
sensors is ten requests, and an earlier year can't be reached. One request replaces them:

```ts
const totals = await irori.totals(["sensor.solar", "sensor.grid_in"], { since, until, per: "hour" });
// { starts: ["2026-01-01T00:00:00+09:00", …],
//   values: { "sensor.solar": [0, 0, null, …], "sensor.grid_in": […] },
//   hours:  { … } }                       // with "day" or "month": how many hours each sum has
```

- `GET /api/history/totals` with the same arguments, for the command line and other programs. It
  needs `history:read`.
- `per` is `hour`, `day` or `month`, on the home's clock. The energy dashboard uses `hour`.
- Counters only. A sensor that isn't one is refused by name.
- `null` is a period with no record. It is not 0. A day or month with some hours missing has the
  sum of the others, and `hours` says how many that is.
- **The recorder has to tell "no reading" from "no change".** Today it writes 0 for a counter in
  every hour without a new reading, also while Irori was stopped or the device was offline. It
  should mark an hour when the sensor was unavailable or Irori wasn't running. A counter that is
  available and doesn't change is a real 0. Hours already recorded can't be told apart afterwards.
- At most 24 entities and 9,000 periods in an answer. More is refused, not cut.
- The same check as `summary`: only entities the page may read, as the person looking.

These additions don't change what `bridge = 1` already does. The extension requires the Irori
version that has them.

## 6. Where the readings come from

| Source | Today | For this dashboard |
|---|---|---|
| ECHONET Lite | Solar power and energy, energy from and to the grid, grid power, water heater energy. Not yet tried on a real device | Works as it is. "Energy sold" of the solar inverter and "Energy to the grid" of the board may be the same energy: choose one |
| Tesla energy site | Power at most every 5 minutes, and today's totals at most every 30, in the default mode (`Balanced`). In `Saving`, 15 and 90 minutes | Needs a change, below |
| Tesla car | `charge_added` counts each charging session, wherever the car is | Needs a counter for charging at home only. Until then, use a metered charger, or the car is part of "Not measured" |
| Metered plugs | Power and energy | Works as it is |
| Forecast.Solar | Expected energy for today and tomorrow | Not used in the first version |

**Tesla's totals land late, and some are lost.** The extension adds up the day so far into one
counter, which restarts at midnight.

- Energy is recorded in the hour it is *read*, up to 30 minutes late (90 in `Saving`).
- What happens between the last read of a day and midnight is never counted: up to 30 minutes of
  energy a day, or 90 in `Saving`. At a constant 1 kW that is up to 0.5 kWh a day, or 1.5.
  It is more when Irori reads less often to stay within Tesla's monthly allowance.

Tesla's answer has steps within the day, five minutes long in the sample answer in `testdata`. That
sample has Home Assistant's field names and made-up values, so this has to be confirmed on a real
site. If it is right, the extension can put each step in its own hour. That needs a way for an
extension to report finished hours, which Irori doesn't have: §5.7 of [protocols.md](protocols.md)
covers only the time before Irori's own record. Until this is done, the daily figures of a
Powerwall home are slightly low and its hourly charts are approximate.

**Past years** can come from Home Assistant: an owner can keep the hourly statistics of the sensors
they choose ([protocols.md](protocols.md) §5.7). They are kept for a sensor that comes through the
Home Assistant extension, or for a device **handed over** from it to another extension
([config.md](config.md) §3.11). A Tesla or ECHONET Lite device that was added on its own, with no
handover, starts with no past.

## 7. Limits

- After Irori was stopped or a device was offline, the energy counted meanwhile is recorded in the
  first hour it is back.
- If `summary_days` is set, older hours are gone and so are their charts.
- Hours start on the hour in UTC. Where the clock is offset by 30 or 45 minutes (India, Nepal), a
  day's edge is off by that much.
- A dashboard made with AI doesn't see this extension's settings. It names its own sensors and does
  its own sums, so its numbers can differ slightly.

## 8. Order of work

1. Totals for several sensors, and hours with no reading (§5.5). First, because hours recorded
   before it can't be corrected.
2. A dashboard in an extension (§5.1).
3. The sensor picker and rows in settings (§5.2, §5.3), then settings in a dashboard (§5.4).
4. The extension: first the calculation, in one file that uses no browser features, with tests for
   §4. Then the page.
5. Tesla: totals in the right hour, and charging at home (§6).
6. The **Try Irori** demo, after review. It has no battery or car, its server stand-in
   (`demo/fake.js`) has to answer the new requests, and `demo/history.js` makes export exactly half
   of the solar, so every chart would show 50%.

Step 5 doesn't hold up the others. Steps 1 to 3 are useful without this dashboard.

Done when, from #155: a live power flow with totals per day, week and month, and how much solar was
used at home and how much was exported.

## 9. Open questions

| Question | Proposal |
|---|---|
| Is stored solar shown as in §2? | Yes: its own part in each solar chart, never silently merged |
| Are monthly price tiers or a fixed charge needed in the first version? | No. Prices by date and hour only |
| Can an owner change the prebuilt dashboard with AI? | Not in the first version. Later: **Make a copy**, which becomes an ordinary dashboard |
| Are the sensors of a real home enough? | Check against a year of real hourly totals before step 4. Needs the owner's permission |

## 10. Not in this spec

- Suggestions from the assistant about when to use power: #120.
- Carbon intensity of the grid: #285.
- Gas and water.
- Controlling loads. That is for flows.
