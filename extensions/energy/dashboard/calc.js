// How the energy figures are worked out. Specification: docs/specs/energy.md §4.
//
// No browser features, no clock and no time zone of its own: every time is text Irori sent in the
// home's time zone ("2026-03-01T09:00:00+09:00"), and its first characters are the home's own date
// and hour. Tests: extensions/energy/tests/calc.test.mjs.

/** Readings taken a moment apart disagree by this much, in kWh, without anything being wrong. */
export const ROUNDING = 0.05;
/** How many days a month starts early, to replace what was in the battery before it. */
export const LEAD_DAYS = 7;
/** How many days before a month say how much a battery gives back, and how many it takes. */
export const EFFICIENCY_DAYS = 30;
const EFFICIENCY_NEEDS = 20;
const EFFICIENCY_ASSUMED = 0.9;
/** The longest a solar inverter that is off at night is silent. */
const NIGHT_HOURS = 18;

const HOUR = 3_600_000;
const DAY = 86_400_000;
/** The five measured values, by the name of their setting. */
export const MEASURED = {
  S: "solar_energy",
  I: "grid_import_energy",
  E: "grid_export_energy",
  C: "battery_charged_energy",
  D: "battery_discharged_energy",
};
const PARTS = ["H", "Es", "Eb", "Sh", "Sb", "Bh", "Gh", "Gb"];

// ---- Dates, as "YYYY-MM-DD" -------------------------------------------------------------------

const utc = (date) => Date.parse(`${date}T00:00:00Z`);
export const addDays = (date, days) => new Date(utc(date) + days * DAY).toISOString().slice(0, 10);
export const daysBetween = (from, to) => Math.round((utc(to) - utc(from)) / DAY);
/** The month `months` after the one `date` is in, as its first day. */
export function addMonths(date, months) {
  const at = Number(date.slice(0, 4)) * 12 + Number(date.slice(5, 7)) - 1 + months;
  return `${String(Math.floor(at / 12)).padStart(4, "0")}-${String((((at % 12) + 12) % 12) + 1).padStart(2, "0")}-01`;
}
/** The Monday of the week `date` is in. */
export const monday = (date) => addDays(date, -((new Date(utc(date)).getUTCDay() + 6) % 7));
export const monthOf = (date) => `${date.slice(0, 7)}-01`;
/** Every month from the one `from` is in to the one `to` is in, as first days. */
export function months(from, to) {
  const all = [];
  for (let month = monthOf(from); month <= to; month = addMonths(month, 1)) all.push(month);
  return all;
}

// ---- One hour ---------------------------------------------------------------------------------

/**
 * Where one hour's energy went (§4.1), or `null` when its readings disagree by more than rounding.
 * Works for power as well: the sums are the same for kW as for kWh.
 */
export function split({ S, I, E, C, D }) {
  const home = S + I + D - E - C;
  if ([S, I, E, C, D].some((v) => v < -ROUNDING) || home < -ROUNDING || E > S + D + ROUNDING) return null;
  const H = Math.max(0, home);
  const Es = Math.min(E, S);
  const Eb = Math.min(E - Es, D);
  const Sh = Math.min(S - Es, H);
  const Sb = S - Es - Sh;
  const Bh = Math.min(D - Eb, H - Sh);
  const Gh = H - Sh - Bh;
  const Gb = Math.max(0, I - Gh);
  return { H, Es, Eb, Sh, Sb, Bh, Gh, Gb };
}

// ---- Prices -----------------------------------------------------------------------------------

const blank = (value) => value === undefined || value === null || value === "";

/** Whether a price row covers `hour`: 2 for its hours, 1 for all day, 0 for not at all. */
function covers(row, hour) {
  if (blank(row.from_hour) && blank(row.to_hour)) return 1;
  const from = blank(row.from_hour) ? 0 : row.from_hour;
  const to = blank(row.to_hour) ? 24 : row.to_hour;
  if (from === to) return 1;
  return (from < to ? hour >= from && hour < to : hour >= from || hour < to) ? 2 : 0;
}

/** The price per kWh of `kind` on `date` at `hour`, or `null` when there is none (§3.2). */
export function price(prices, kind, date, hour) {
  const rows = (prices || []).filter((row) => row.kind === kind && row.from_date <= date);
  if (!rows.length) return null;
  const newest = rows.reduce((last, row) => (row.from_date > last ? row.from_date : last), "");
  let best = null;
  let rank = 0;
  for (const row of rows) {
    if (row.from_date !== newest) continue;
    const how = covers(row, hour);
    // Of two that fit equally, the one further down the list.
    if (how && how >= rank) [best, rank] = [row.price, how];
  }
  return best;
}

// ---- Months -----------------------------------------------------------------------------------

/**
 * How much of what goes into the battery comes out again (§4.2), for the month starting at
 * `month`. `days` is Irori's answer `per: "day"` for the two battery counters, in any unit.
 */
export function efficiency(days, charged, discharged, month) {
  const from = addDays(month, -EFFICIENCY_DAYS);
  let [went, came, known] = [0, 0, 0];
  days.starts.forEach((start, i) => {
    const date = start.slice(0, 10);
    const [c, d] = [days.values[charged.id][i], days.values[discharged.id][i]];
    if (date < from || date >= month || c === null || d === null) return;
    went += c * charged.factor;
    came += d * discharged.factor;
    known += 1;
  });
  if (known < EFFICIENCY_NEEDS || went <= 0) return EFFICIENCY_ASSUMED;
  return Math.min(1, Math.max(0.7, came / went));
}

/**
 * An inverter that is off at night has no reading then, and made nothing. So hours with no solar
 * reading count as 0 when they go past midnight, aren't longer than a night, and every other meter
 * was read. In any other gap the solar is unknown. A gap that is still open is taken for a night
 * when it began in the afternoon or later; if it turns out longer, it becomes unknown.
 */
function quietNights(rows) {
  for (let i = 0; i < rows.length; i++) {
    if (rows[i].S !== null) continue;
    let end = i;
    while (end < rows.length && rows[end].S === null) end++;
    const gap = rows.slice(i, end);
    const midnight = gap.some((row) => row.hour === 0) && i > 0;
    const evening = gap[0].hour >= 15 && gap.at(-1).going;
    const others = gap.every((row) => [row.I, row.E, row.C, row.D].every((v) => v !== null));
    if ((midnight || evening) && others && gap.length <= NIGHT_HOURS) for (const row of gap) row.S = 0;
    i = end;
  }
}

/**
 * Every hour of one calendar month, worked out whole (§4.2).
 *
 * `hours` is Irori's answer `per: "hour"`, starting at least `LEAD_DAYS` before the month and
 * ending at least a day after it, or now.
 * `sensors` gives `{ id, factor }` by setting name, `factor` being the kWh in one of its unit;
 * `loads` lists the car and the appliances the same way. `now` is the time in milliseconds.
 */
export function month({ first, hours, sensors, loads = [], prices = [], now, gives = EFFICIENCY_ASSUMED }) {
  const next = addMonths(first, 1);
  const lead = addDays(first, -LEAD_DAYS);
  const read = (sensor, i) => {
    const value = hours.values[sensor.id][i];
    return value === null ? null : value * sensor.factor;
  };
  let rows = [];
  hours.starts.forEach((start, i) => {
    const date = start.slice(0, 10);
    const at = Date.parse(start);
    if (date < lead || date > next || at >= now) return;
    const row = { start, at, date, hour: Number(start.slice(11, 13)), going: at + HOUR > now };
    // A part with no sensor is 0: there isn't one.
    for (const [key, name] of Object.entries(MEASURED)) row[key] = sensors[name] ? read(sensors[name], i) : 0;
    row.loads = loads.map((load) => read(load, i));
    rows.push(row);
  });
  if (sensors[MEASURED.S]) quietNights(rows);
  // The day after was only there to show where the month's last night ends.
  rows = rows.filter((row) => row.date < next);

  // What is in the battery, by where it came from. What was there before is unknown, and what is
  // taken beyond these two counts as grid energy.
  let [solar, grid] = [0, 0];
  for (const row of rows) {
    const missing = Object.keys(MEASURED).some((key) => row[key] === null);
    const parts = missing ? null : split(row);
    row.state = missing ? "missing" : parts ? "ok" : "disagree";
    if (!parts) continue;
    Object.assign(row, parts);
    solar += row.Sb * gives;
    grid += row.Gb * gives;
    const out = row.Bh + row.Eb;
    const held = solar + grid;
    const taken = Math.min(out, held);
    const fromSolar = held > 0 ? (taken * solar) / held : 0;
    row.BhS = out > 0 ? (row.Bh * fromSolar) / out : 0;
    solar -= fromSolar;
    grid -= taken - fromSolar;
  }

  const wanted = rows.filter((row) => row.date >= first);
  for (const row of wanted) {
    row.cost = 0;
    row.income = 0;
    row.unpriced = { import: 0, export: 0 };
    for (const [key, kind, into] of [["I", "import", "cost"], ["E", "export", "income"]]) {
      if (!row[key]) continue;
      const each = price(prices, kind, row.date, row.hour);
      if (each === null) row.unpriced[kind] = row[key];
      else row[into] = row[key] * each;
    }
  }
  return wanted;
}

// ---- Sums -------------------------------------------------------------------------------------

/**
 * Hours added up. The measured values (`S`, `I`, `E`, `C`, `D`) count every hour that has them.
 * The parts count only hours that could be worked out, and `of` has what was measured in those, so
 * that a share is always a sum divided by a sum of the same hours.
 */
export function sum(rows) {
  const total = {
    hours: 0, known: 0, disagree: 0, ok: 0,
    S: 0, I: 0, E: 0, C: 0, D: 0, BhS: 0,
    cost: 0, income: 0, unpriced: { import: 0, export: 0 },
    of: { S: 0, I: 0, E: 0 },
  };
  for (const key of PARTS) total[key] = 0;
  for (const row of rows) {
    // The hour that is still going on isn't missing: its first reading may be yet to come.
    if (!(row.going && row.state === "missing")) total.hours += 1;
    for (const key of Object.keys(MEASURED)) total[key] += row[key] ?? 0;
    total.cost += row.cost;
    total.income += row.income;
    total.unpriced.import += row.unpriced.import;
    total.unpriced.export += row.unpriced.export;
    if (row.state !== "missing") total.known += 1;
    if (row.state === "disagree") total.disagree += 1;
    if (row.state !== "ok") continue;
    total.ok += 1;
    for (const key of PARTS) total[key] += row[key];
    total.BhS += row.BhS;
    for (const key of Object.keys(total.of)) total.of[key] += row[key];
  }
  return total;
}

/** `part` of `whole` from 0 to 1, or `null` when there is almost nothing to divide by. */
export const share = (part, whole) => (whole > ROUNDING ? Math.min(1, Math.max(0, part / whole)) : null);
/** How much of the solar wasn't exported: used directly or stored. */
export const notExported = (total) => share(total.of.S - total.Es, total.of.S);
/** How much of the home's use didn't come from the grid, now or through the battery. */
export const selfSufficient = (total) => share(total.Sh + total.BhS, total.H);

/** Rows in groups, in the order the groups first come: `[[key, rows], …]`. */
export function group(rows, key) {
  const groups = new Map();
  for (const row of rows) {
    const k = key(row);
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k).push(row);
  }
  return [...groups];
}

/**
 * For each day, the smaller of the solar exported and the energy imported (§4.3): the most of the
 * import that using power at other hours could have covered.
 */
export function coverable(rows) {
  const ok = rows.filter((row) => row.state === "ok");
  return group(ok, (row) => row.date).reduce((covered, [, day]) => {
    const total = sum(day);
    return covered + Math.min(total.Es, total.of.I);
  }, 0);
}

/**
 * What used the energy: one entry for each of the month's `loads`, in their order, and last the
 * rest, `null` for a name. Each has its kWh and how much was solar, battery and grid, taking the
 * home's own proportions in each hour. Only hours that could be worked out count.
 */
export function uses(rows, loads) {
  const ok = rows.filter((row) => row.state === "ok");
  const named = loads.map((_, i) => {
    const use = { kwh: 0, parts: [0, 0, 0], missing: 0 };
    for (const row of ok) {
      const kwh = row.loads[i];
      if (kwh === null) {
        if (!row.going) use.missing += 1;
        continue;
      }
      use.kwh += kwh;
      if (row.H > 0) ["Sh", "Bh", "Gh"].forEach((key, j) => (use.parts[j] += (kwh * row[key]) / row.H));
    }
    return use;
  });
  const total = sum(ok);
  const rest = Math.max(0, total.H - named.reduce((all, use) => all + use.kwh, 0));
  const left = [total.Sh, total.Bh, total.Gh].map((part, j) =>
    Math.max(0, part - named.reduce((all, use) => all + use.parts[j], 0)),
  );
  // Meters read a moment apart can leave one of the three below 0: the others then make up `rest`.
  const scale = left.reduce((a, b) => a + b, 0);
  return { named, rest: { kwh: rest, parts: left.map((part) => (scale > 0 ? (part * rest) / scale : 0)), missing: 0 } };
}

/** The kWh, or the kW, in one of `unit`; `null` for a unit that is neither. */
export function factor(unit) {
  return { Wh: 0.001, kWh: 1, MWh: 1000, W: 0.001, kW: 1, MW: 1000 }[unit] ?? null;
}
