// The energy dashboard's page: reads the sensors chosen in the extension's settings and draws
// what calc.js works out from them. Specification: docs/specs/energy.md.
import { irori } from "/irori/v1/irori.js";
import * as calc from "./calc.js";

const $ = (id) => document.getElementById(id);
const esc = (text) =>
  String(text).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const SOLAR = "var(--solar)";
const BATTERY = "var(--battery)";
const GRID = "var(--grid)";
const USE = "var(--use)";
const HOUR = 3_600_000;
/** How often the numbers are read again while the page is open. */
const REFRESH = 5 * 60_000;
/** The most sensors and months Irori is asked for at once. */
const MOST_ENTITIES = 24;
const MOST_MONTHS = 6;
/** An amount too small to draw or name. */
const NOTHING = 0.05;

// ---- Words ------------------------------------------------------------------------------------

const num = (value) => {
  const n = Math.abs(value) < 0.05 ? 0 : value;
  const digits = Math.abs(n) >= 100 ? 0 : 1;
  return n.toLocaleString("en-GB", { minimumFractionDigits: digits, maximumFractionDigits: digits });
};
const percent = (part) => (part === null ? "–" : `${Math.round(part * 100)}%`);
const day = (date, options) =>
  new Date(`${date}T00:00:00Z`).toLocaleDateString("en-GB", { timeZone: "UTC", ...options });
const short = (date) => day(date, { day: "numeric", month: "short" });
const clock = (hour) => `${String(hour).padStart(2, "0")}:00`;
const plural = (n, word) => `${n.toLocaleString("en-GB")} ${word}${n === 1 ? "" : "s"}`;
const list = (words) =>
  words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`;
const ago = (ms) => {
  const minutes = Math.round(ms / 60_000);
  if (minutes < 1) return "less than a minute ago";
  if (minutes < 90) return `${plural(minutes, "minute")} ago`;
  if (minutes < 48 * 60) return `${plural(Math.round(minutes / 60), "hour")} ago`;
  return `${plural(Math.round(minutes / 1440), "day")} ago`;
};

// ---- What was chosen --------------------------------------------------------------------------

let settings = {};
let home = { entities: [], devices: [], states: [] };
let maySet = false;
/** `{ id, factor }` by setting name, for the energy sensors that can be read. */
let sensors = {};
let loads = [];
let prices = [];
const states = new Map();

const has = (key) => !!sensors[calc.MEASURED[key]];
const hasBattery = () => has("C");
const kinds = (kwh) => [["Solar", SOLAR, has("S")], ["Battery", BATTERY, hasBattery()], ["Grid", GRID, true]]
  .filter(([, , there]) => there).map(([name, colour], i) => [name, colour, kwh?.[i]]);

const entity = (id) => home.entities.find((entity) => entity.id === id);
function named(id) {
  const found = entity(id);
  const device = found && home.devices.find((device) => device.id === found.device_id);
  if (!found) return id;
  // "Energy" alone says nothing about which plug it is.
  return device && !found.name.toLowerCase().includes(device.name.toLowerCase()) ? `${device.name}: ${found.name}` : found.name;
}
/** An appliance's name: its device's, which is what the person calls it. */
function applianceName(id) {
  const found = entity(id);
  const device = found && home.devices.find((device) => device.id === found.device_id);
  return device ? device.name : found ? found.name : id;
}

/** Reads the settings into sensors, and answers what is wrong with them. */
function choose() {
  const notices = [];
  let blocked = false;
  const where = maySet ? "Open Settings above to change this." : "An owner can change this in the extension's settings.";
  const sensor = (id) => {
    const found = entity(id);
    if (!found) return { problem: "gone" };
    const factor = calc.factor(found.capabilities.unit);
    return factor === null ? { problem: "unit" } : { id, factor };
  };
  sensors = {};
  const gone = [];
  const units = [];
  for (const name of Object.values(calc.MEASURED)) {
    if (!settings[name]) continue;
    const found = sensor(settings[name]);
    if (!found.problem) sensors[name] = found;
    // Home use is worked out from all of these: without one of them every figure would be wrong.
    else {
      blocked = true;
      (found.problem === "gone" ? gone : units).push(settings[name]);
    }
  }
  if (gone.length && !maySet) {
    notices.push("This dashboard needs sensors that are not in your rooms, so it cannot show the totals.");
  } else if (gone.length) {
    notices.push(
      `${list(gone.map((id) => `"${id}"`))} ${gone.length === 1 ? "is" : "are"} not in Irori any more. The totals need ${gone.length === 1 ? "it" : "them"}, so they are not shown. ${where}`,
    );
  }
  if (units.length) notices.push(`${list(units.map((id) => `"${named(id)}"`))} does not count in Wh, kWh or MWh. ${where}`);

  const battery = [calc.MEASURED.C, calc.MEASURED.D];
  if (battery.filter((name) => settings[name]).length === 1) {
    notices.push(`The battery needs two sensors, for energy in and energy out. Only one is set, so the battery is not shown. ${where}`);
    for (const name of battery) delete sensors[name];
  }
  if (!settings[calc.MEASURED.I]) {
    blocked = true;
    notices.push(
      maySet
        ? "Choose the sensors that this dashboard shows. Open Settings above. It needs at least the energy from the grid."
        : "The sensors for this dashboard are not chosen yet. An owner can choose them in the extension's settings.",
    );
  } else if (settings[calc.MEASURED.S] && !settings[calc.MEASURED.E]) {
    notices.push(`No sensor is set for the energy to the grid, so all solar counts as used at home. ${where}`);
  }

  loads = [];
  const hidden = [];
  const taken = new Set(Object.values(sensors).map((sensor) => sensor.id));
  for (const [id, name] of [[settings.car_energy, "Car"], ...(settings.appliances || []).map((id) => [id, null])]) {
    if (!id || taken.has(id)) continue;
    taken.add(id);
    const found = sensor(id);
    if (found.problem) hidden.push(id);
    else loads.push({ ...found, name: name ?? applianceName(id) });
  }
  // Two sensors of one device have to be told apart.
  for (const load of loads) {
    if (loads.filter((other) => other.name === load.name).length > 1) load.label = named(load.id);
  }
  for (const load of loads) load.name = load.label ?? load.name;
  // Somebody who sees none of them has no "What used it" either, so there is nothing to explain.
  if (hidden.length && !blocked && (maySet || loads.length)) {
    notices.push(
      maySet
        ? `${list(hidden.map((id) => `"${id}"`))} ${hidden.length === 1 ? "is" : "are"} not in Irori any more, or ${hidden.length === 1 ? "does" : "do"} not count in Wh, kWh or MWh. That energy is part of "Not measured".`
        : `Some appliances are not in your rooms. Their energy is part of "Not measured".`,
    );
  }
  prices = settings.prices || [];
  return { notices, blocked };
}

// ---- Reading ----------------------------------------------------------------------------------

/** Every month read so far, worked out: its first day, then its hours. */
const known = new Map();
/** The home's own date now, and the first month with any reading. */
let today = null;
let oldest = null;

const iso = (ms) => new Date(ms).toISOString();
/** A time safely before the day starts, in any time zone. */
const before = (date) => iso(Date.parse(`${date}T00:00:00Z`) - 15 * HOUR);
const after = (date, now) => iso(Math.min(now, Date.parse(`${date}T00:00:00Z`) + 15 * HOUR));
const chunks = (all, size) =>
  Array.from({ length: Math.ceil(all.length / size) }, (_, i) => all.slice(i * size, (i + 1) * size));

/** `irori.totals` for any number of sensors. */
async function totals(ids, period) {
  const answers = await Promise.all(chunks(ids, MOST_ENTITIES).map((some) => irori.totals(some, period)));
  return { starts: answers[0].starts, values: Object.assign({}, ...answers.map((answer) => answer.values)) };
}

/** Works out the months that aren't yet known. Those next to each other are read together. */
async function read(wanted) {
  const now = Date.now();
  const missing = wanted.filter((month) => !known.has(month) && month <= today && month >= oldest);
  const runs = [];
  for (const month of missing) {
    const run = runs.at(-1);
    if (run && run.length < MOST_MONTHS && calc.addMonths(run.at(-1), 1) === month) run.push(month);
    else runs.push([month]);
  }
  const ids = [...new Set([...Object.values(sensors), ...loads].map((sensor) => sensor.id))];
  const battery = [sensors[calc.MEASURED.C], sensors[calc.MEASURED.D]];
  await Promise.all(
    runs.map(async (run) => {
      const next = calc.addMonths(run.at(-1), 1);
      const [hours, days] = await Promise.all([
        totals(ids, {
          since: before(calc.addDays(run[0], -calc.LEAD_DAYS)),
          // The day after as well: it says where the last night ends.
          until: after(calc.addDays(next, 1), now),
          per: "hour",
        }),
        hasBattery()
          ? totals(battery.map((sensor) => sensor.id), {
              since: before(calc.addDays(run[0], -calc.EFFICIENCY_DAYS)),
              until: after(next, now),
              per: "day",
            })
          : null,
      ]);
      for (const first of run) {
        const gives = days ? calc.efficiency(days, battery[0], battery[1], first) : undefined;
        known.set(first, calc.month({ first, hours, sensors, loads, prices, now, gives }));
      }
    }),
  );
}

/** The date it is at home, from the last hour Irori has, and how far back there is anything. */
async function when() {
  const now = Date.now();
  const ids = Object.values(sensors).map((sensor) => sensor.id);
  const [hour, all] = await Promise.all([
    irori.totals(ids.slice(0, 1), { since: iso(now - 1000), until: iso(now), per: "hour" }),
    oldest ? null : irori.totals(ids, { since: iso(now - 30 * 365 * 24 * HOUR), until: iso(now), per: "month" }),
  ]);
  const was = today;
  today = hour.starts.at(-1).slice(0, 10);
  if (all) {
    const first = all.starts.findIndex((_, i) => Object.values(all.values).some((values) => values[i] !== null));
    oldest = calc.monthOf(first < 0 ? today : all.starts[first].slice(0, 10));
  }
  return was;
}

/** The hours from one day to another, both included, as far as they are read. */
const between = (from, to) =>
  calc.months(from, to).flatMap((month) => known.get(month) || []).filter((row) => row.date >= from && row.date <= to);

// ---- Drawing ----------------------------------------------------------------------------------

function tip(event, text) {
  const el = $("tip");
  el.hidden = !text;
  if (!text) return;
  el.textContent = text;
  el.style.left = `${Math.max(6, Math.min(innerWidth - el.offsetWidth - 6, event.clientX + 12))}px`;
  const above = event.clientY - el.offsetHeight - 12;
  el.style.top = `${above < 6 ? event.clientY + 18 : above}px`;
}
addEventListener("scroll", () => tip(null, ""), { passive: true });

function nice(x) {
  const p = 10 ** Math.floor(Math.log10(x || 1));
  return [1, 2, 2.5, 5, 10].map((k) => k * p).find((k) => k >= x * 0.999);
}

/**
 * Stacked columns above and below one line. Each of `data` has `up` and `down`, lists of
 * `[value, colour]` from the line outwards, a `label` under it, a `cap` over it and a `tip`.
 */
function columns(el, data, { height = 230, top = 20, label = 34, cap = 34 } = {}) {
  const width = el.clientWidth;
  if (!width || !data.length) return;
  const [left, bottom] = [40, 24];
  const total = (parts) => parts.reduce((all, part) => all + part[0], 0);
  let high = Math.max(...data.map((x) => total(x.up)), 0.1);
  let low = Math.max(...data.map((x) => total(x.down || [])), 0);
  const step = nice((high + low) / 4);
  high = Math.ceil(high / step - 0.02) * step;
  low = low > 0.001 ? Math.ceil(low / step - 0.02) * step : 0;
  const y = (v) => top + ((high - v) / (high + low)) * (height - top - bottom);
  const each = (width - left) / data.length;
  const w = Math.min(24, each * 0.72);
  let svg = "";
  for (let n = Math.round(-low / step); n * step <= high + step / 10; n++) {
    const v = n * step;
    svg += `<path d="M${left} ${y(v)}H${width}" stroke="${n === 0 ? "var(--muted)" : "var(--line)"}"/>`;
    svg += `<text x="${left - 7}" y="${y(v) + 4}" text-anchor="end">${Number(Math.abs(v).toFixed(2)).toLocaleString("en-GB")}</text>`;
  }
  const every = Math.ceil(label / each);
  const capped = Math.ceil(cap / each);
  data.forEach((x, i) => {
    const at = left + each * i + (each - w) / 2;
    for (const [parts, sign] of [[x.up, 1], [x.down || [], -1]]) {
      let from = 0;
      const drawn = parts.filter((part) => part[0] > 1e-6);
      drawn.forEach(([v, colour], j) => {
        const last = j === drawn.length - 1;
        const [a, b] = [y(sign * from), y(sign * (from + v))];
        from += v;
        const h = Math.max(0.8, Math.abs(a - b) - (last ? 0 : 2));
        const r = last ? Math.min(4, h, w / 2) : 0;
        // Away from the line: up for what was used, down for what left.
        const [start, end, turn] = sign > 0 ? [a, a - h, r] : [a, a + h, -r];
        svg += `<path fill="${colour}" d="M${at} ${start}V${end + turn}q0 ${-turn} ${r} ${-turn}H${at + w - r}q${r} 0 ${r} ${turn}V${start}z"/>`;
      });
    }
    if (x.cap && i % capped === 0) {
      svg += `<text x="${at + w / 2}" y="${each < cap ? 12 : y(total(x.up)) - 6}" text-anchor="middle" style="fill:var(--fg)">${esc(x.cap)}</text>`;
    }
    if (i % every === 0) svg += `<text x="${at + w / 2}" y="${height - 6}" text-anchor="middle">${esc(x.label)}</text>`;
    svg += `<rect class="hit" data-i="${i}" x="${left + each * i}" y="0" width="${each}" height="${height - bottom}" fill="transparent"/>`;
  });
  el.setAttribute("height", height);
  el.innerHTML = svg;
  const show = (event) => {
    const i = event.target.dataset?.i;
    tip(event, i === undefined ? "" : data[i].tip);
  };
  el.onpointermove = show;
  el.onpointerdown = show;
  el.onpointerleave = () => tip(null, "");
}

const table = (head, rows) =>
  `<table><thead><tr>${head.map((cell) => `<th scope="col">${esc(cell)}</th>`).join("")}</tr></thead><tbody>${rows
    .map((row) => `<tr>${row.map((cell) => `<td>${esc(cell)}</td>`).join("")}</tr>`)
    .join("")}</tbody></table>`;
const key = (parts, before) =>
  (before ? `<span>${esc(before)}</span>` : "") +
  parts.map(([name, colour]) => `<span><i style="--c:${colour}"></i>${esc(name)}</span>`).join("");
function choices(el, names, chosen, pick) {
  el.innerHTML = names
    .map((name) => `<button type="button" aria-pressed="${name === chosen}">${esc(name)}</button>`)
    .join("");
  el.onclick = (event) => {
    const button = event.target.closest("button");
    if (!button) return;
    const at = [...el.children].indexOf(button);
    pick(names[at]);
    // Drawn again with the choice in it: the keyboard stays where it was.
    el.children[at]?.focus();
  };
}

// ---- Now --------------------------------------------------------------------------------------

function drawNow() {
  const wanted = [
    ["grid", settings.grid_power, true],
    ["solar", settings.solar_power, !!settings[calc.MEASURED.S]],
    ["battery", settings.battery_power, hasBattery()],
    ["car", settings.car_power, false],
  ];
  const chosen = wanted.filter(([, id]) => id);
  const lacking = wanted.filter(([, id, needed]) => needed && !id).map(([name]) => name);
  // Nobody chose any: an owner is told once, and everybody else sees no empty card.
  // Nor one for sensors outside their rooms.
  $("now").hidden = !maySet && (!chosen.length || chosen.some(([name, id]) => name !== "car" && !entity(id)));
  if ($("now").hidden) return;
  const say = (text) => {
    $("now-say").hidden = !text;
    $("now-say").textContent = text || "";
    $("flow").style.display = text ? "none" : "";
  };
  $("now-age").textContent = "";
  if (lacking.length) {
    return say(
      maySet
        ? `To see the power flow, choose the sensor for ${list(lacking)} power in Settings.`
        : `The power flow needs a sensor for ${list(lacking)} power. An owner can choose it in the extension's settings.`,
    );
  }
  const power = {};
  const silent = [];
  let read = Infinity;
  for (const [name, id] of chosen) {
    const record = states.get(id);
    const factor = calc.factor(entity(id)?.capabilities.unit);
    const value = record?.availability === "available" ? record.state?.value : null;
    if (typeof value !== "number" || factor === null) {
      if (name !== "car") silent.push(entity(id) ? named(id) : id);
      continue;
    }
    power[name] = value * factor * (settings[`${name}_power_reversed`] ? -1 : 1);
    read = Math.min(read, Date.parse(record.last_reported ?? record.last_updated));
  }
  if (silent.length) return say(`There is no power reading from ${list(silent.map((name) => `"${name}"`))}.`);
  $("now-age").textContent = `Oldest reading ${ago(Date.now() - read)}`;
  const [grid, battery, solar] = [power.grid, power.battery ?? 0, Math.max(0, power.solar ?? 0)];
  const parts = calc.split({
    S: solar,
    I: Math.max(0, grid),
    E: Math.max(0, -grid),
    C: Math.max(0, -battery),
    D: Math.max(0, battery),
  });
  if (!parts) {
    const words = [`solar ${num(solar)} kW`, `grid ${num(grid)} kW`, `battery ${num(battery)} kW`];
    return say(
      `The readings do not fit together, so the flow cannot be calculated: ${list(words.filter((_, i) => [has("S"), true, hasBattery()][i]))}. This can happen for a moment when they are read at different times. If it continues, check the "Reverse" settings.`,
    );
  }
  say("");
  flow(parts, Math.min(Math.max(0, power.car ?? 0), parts.H));
}

/** From solar, battery and grid on the left to where it goes on the right; widths are kW. */
function flow(p, car) {
  const el = $("flow");
  const W = el.clientWidth;
  if (!W) return;
  const level = states.get(settings.battery_level)?.state?.value;
  const battery = typeof level === "number" ? `Battery, ${Math.round(level)}%` : "Battery";
  const narrow = W < 500;
  const [n, lx, rx] = [9, narrow ? 92 : 130, W - (narrow ? 122 : 170)];
  const toCar = p.H > 0 ? car / p.H : 0;
  const from = [
    ["Solar", SOLAR, [p.Sh * (1 - toCar), p.Sh * toCar, p.Sb, p.Es], ""],
    [battery, BATTERY, [p.Bh * (1 - toCar), p.Bh * toCar, 0, p.Eb], "supplying "],
    ["Grid", GRID, [p.Gh * (1 - toCar), p.Gh * toCar, p.Gb, 0], "importing "],
  ]
    .map(([name, colour, to, verb]) => ({ name, colour, to, verb, kw: to.reduce((a, b) => a + b, 0) }))
    .filter((source) => source.kw >= NOTHING);
  const to = [
    ["Home", "var(--fg)", ""],
    ["Car", USE, "charging "],
    [battery, BATTERY, "charging "],
    ["Grid", GRID, "exporting "],
  ]
    .map(([name, colour, verb], i) => ({ name, colour, verb, i, kw: from.reduce((all, source) => all + source.to[i], 0) }))
    .filter((target) => target.kw >= NOTHING);
  if (!from.length || !to.length) {
    el.setAttribute("height", 30);
    el.innerHTML = `<text x="0" y="18">Less than ${NOTHING} kW.</text>`;
    return;
  }
  const scale = 120 / from.reduce((all, source) => all + source.kw, 0);
  const gap = 36;
  const H = 130 + gap * Math.max(from.length, to.length);
  const place = (all) => {
    let y = (H - all.reduce((sum, x) => sum + x.kw * scale, 0) - gap * (all.length - 1)) / 2;
    for (const x of all) {
      x.y = y;
      x.h = x.kw * scale;
      x.next = y;
      y += x.h + gap;
    }
  };
  place(from);
  place(to);
  let svg = "";
  const m = (lx + n + rx) / 2;
  for (const source of from) {
    for (const target of to) {
      const h = source.to[target.i] * scale;
      if (h < 0.3) continue;
      const [a, b] = [source.next, target.next];
      svg += `<path d="M${lx + n} ${a}C${m} ${a} ${m} ${b} ${rx} ${b}V${b + h}C${m} ${b + h} ${m} ${a + h} ${lx + n} ${a + h}z" fill="${source.colour}" opacity=".34"/>`;
      source.next += h;
      target.next += h;
    }
  }
  const words = (x, one, two, y) =>
    `<text class="v" x="${x}" y="${y - 2}">${esc(one)}</text><text x="${x}" y="${y + 14}">${esc(two)}</text>`;
  for (const s of from) {
    svg += `<rect x="${lx}" y="${s.y}" width="${n}" height="${s.h}" rx="2" fill="${s.colour}"/>`;
    svg += words(0, narrow ? s.name.replace(",", "") : s.name, `${narrow ? "" : s.verb}${num(s.kw)} kW`, s.y + s.h / 2);
  }
  for (const t of to) {
    svg += `<rect x="${rx}" y="${t.y}" width="${n}" height="${t.h}" rx="2" fill="${t.colour}"/>`;
    svg += words(rx + n + 8, narrow ? t.name.replace(",", "") : t.name, `${t.verb}${num(t.kw)} kW`, t.y + t.h / 2);
  }
  el.setAttribute("height", H);
  const told = (all) => list(all.map((x) => `${x.name} ${num(x.kw)} kW`));
  el.setAttribute("aria-label", `Power from ${told(from)}, to ${told(to)}`);
  el.innerHTML = svg;
}

// ---- Totals -----------------------------------------------------------------------------------

const PERIODS = ["Day", "Week", "Month", "Year"];
/** The period shown, by a date in it. */
const shown = { period: "Day", date: null, by: "Hour", part: "Year", year: null };

function span(period, date) {
  if (period === "Day") {
    return { from: date, to: date, title: date === today ? "Today" : day(date, { weekday: "short", day: "numeric", month: "short", year: "numeric" }), now: "So far today", past: `On ${day(date, { day: "numeric", month: "long" })}` };
  }
  if (period === "Week") {
    const from = calc.monday(date);
    const to = calc.addDays(from, 6);
    return { from, to, title: `${short(from)} – ${short(to)} ${to.slice(0, 4)}`, now: "So far this week", past: "That week" };
  }
  if (period === "Month") {
    const from = calc.monthOf(date);
    const title = day(from, { month: "long", year: "numeric" });
    return { from, to: calc.addDays(calc.addMonths(from, 1), -1), title, now: "So far this month", past: `In ${title}` };
  }
  const year = date.slice(0, 4);
  return { from: `${year}-01-01`, to: `${year}-12-31`, title: year, now: "So far this year", past: `In ${year}` };
}
function move(by) {
  const at = span(shown.period, shown.date);
  const date = by < 0 ? calc.addDays(at.from, -1) : calc.addDays(at.to, 1);
  shown.date = date > today ? today : date;
  drawTotals();
}

/** The groups of a period's columns: a name for the axis, one for the words, and the hours. */
function buckets(period, at, rows) {
  const of = (key) => new Map(calc.group(rows, key));
  if (period === "Day") {
    // Two hours have the same name on the day the clock goes back: one column holds both.
    const hours = of((row) => row.hour);
    return Array.from({ length: 24 }, (_, h) => [String(h), `${clock(h)} – ${clock(h + 1)}`, hours.get(h) || []]);
  }
  if (period === "Year") {
    const all = of((row) => calc.monthOf(row.date));
    return calc.months(at.from, at.to).map((month) => [
      day(month, { month: "short" }), day(month, { month: "long", year: "numeric" }), all.get(month) || [],
    ]);
  }
  const days = of((row) => row.date);
  return Array.from({ length: calc.daysBetween(at.from, at.to) + 1 }, (_, i) => {
    const date = calc.addDays(at.from, i);
    const label = period === "Week" ? day(date, { weekday: "short" }) : String(Number(date.slice(8)));
    return [label, day(date, { weekday: "short", day: "numeric", month: "long" }), days.get(date) || []];
  });
}

const sameMix = (total) => [total.Sh, total.Bh, total.Gh];
const money = (() => {
  const plain = (value) => value.toLocaleString("en-GB", { maximumFractionDigits: 2 });
  return (value) => {
    const code = (settings.currency || "").toUpperCase();
    try {
      return code ? new Intl.NumberFormat("en-GB", { style: "currency", currency: code, currencyDisplay: "narrowSymbol" }).format(value) : plain(value);
    } catch {
      return `${plain(value)} ${code}`;
    }
  };
})();

/** What a person should know about hours that are missing or don't add up. */
function gaps(total) {
  const all = [];
  if (total.known < total.hours) {
    all.push(`Data for ${total.known.toLocaleString("en-GB")} of ${plural(total.hours, "hour")}. The figures do not include the rest.`);
  }
  if (total.disagree) {
    all.push(
      `In ${plural(total.disagree, "hour")} the readings do not fit together. Solar, import and export include ${total.disagree === 1 ? "it" : "them"}. Home use and the shares do not.`,
    );
  }
  return all;
}

/**
 * The same for the solar part. All of it is about where energy went, so an hour that doesn't add up
 * is left out of every figure there, also of solar and export, which the totals above include.
 */
function solarGaps(total) {
  const all = gaps({ ...total, disagree: 0 });
  if (total.disagree) {
    all.push(`In ${plural(total.disagree, "hour")} the readings do not fit together. This section does not include ${total.disagree === 1 ? "it" : "them"}.`);
  }
  return all;
}

let drawing = 0;
async function drawTotals() {
  const turn = ++drawing;
  const at = span(shown.period, shown.date);
  choices($("period"), PERIODS, shown.period, (period) => {
    shown.period = period;
    drawTotals();
  });
  $("when").textContent = at.title;
  $("earlier").disabled = at.from <= oldest;
  $("later").disabled = at.to >= today;
  $("totals").classList.add("reading");
  $("loads").classList.add("reading");
  try {
    await read(calc.months(at.from, at.to));
  } catch (error) {
    if (turn === drawing) failed(error);
    return;
  }
  // Another period was chosen meanwhile.
  if (turn !== drawing) return;
  $("totals").classList.remove("reading");
  $("loads").classList.remove("reading");
  const rows = between(at.from, at.to);
  const t = calc.sum(rows);
  const open = at.to >= today;
  const opening = open ? at.now : at.past;

  const solar = t.of.S;
  const parts = [
    [calc.share(t.Sh, solar), "was used directly"],
    ...(hasBattery() ? [[calc.share(t.Sb, solar), "was stored in the battery"]] : []),
    ...(has("E") ? [[calc.share(t.Es, solar), "was exported"]] : []),
  ];
  $("say").textContent = !t.known
    ? "There are no readings in this period."
    : has("S") && parts[0][0] !== null
      ? `${opening}, ${list(parts.map(([part, what], i) => `${percent(part)}${i ? "" : " of the solar"} ${what}`))}. ${num(t.I)} kWh was imported.`
      : `${opening}, the home used ${num(t.H)} kWh. ${has("S") ? "Almost no solar was made. " : ""}${num(t.I)} kWh was imported.`;

  const supplied = calc.selfSufficient(t);
  const figures = [
    ...(has("S") ? [[SOLAR, t.S, "Solar made"], [SOLAR, t.Sh, "Solar used directly"]] : []),
    ...(has("S") && hasBattery() ? [[BATTERY, t.Sb, "Solar stored"]] : []),
    ...(has("E") ? [[GRID, t.E, t.Eb > NOTHING ? `Exported, ${num(t.Eb)} from the battery` : "Exported"]] : []),
    [GRID, t.I, t.Gb > NOTHING ? `Imported, ${num(t.Gb)} to the battery` : "Imported"],
    [USE, t.H, has("S") && supplied !== null ? `Home use, ${percent(supplied)} self-sufficient` : "Home use"],
  ];
  $("figures").innerHTML = figures
    .map(([colour, kwh, words]) => `<div style="--c:${colour}"><b>${num(kwh)} <small>kWh</small></b>${esc(words)}</div>`)
    .join("");
  // Nothing in front of a unit is mistaken for a price: no rows, no money.
  const costs = [];
  if (prices.length) {
    costs.push(`Energy cost ${money(t.cost)}`);
    if (has("E")) costs.push(`export income ${money(t.income)}`, `net cost ${money(t.cost - t.income)}`);
  }
  $("cost").textContent = costs.join(" · ");
  const missed = gaps(t);
  for (const [kind, kwh] of Object.entries(t.unpriced)) {
    if (prices.length && kwh > NOTHING) missed.push(`No ${kind} price is set for ${num(kwh)} kWh, so the cost does not include it.`);
  }
  $("gaps").innerHTML = missed.map((text) => `<li>${esc(text)}</li>`).join("");

  const groups = buckets(shown.period, at, rows).map(([label, name, hours]) => ({ label, name, t: calc.sum(hours), any: hours.length > 0 }));
  const below = [
    ...(has("S") && hasBattery() ? [["Battery", BATTERY]] : []),
    ...(has("S") && has("E") ? [["Grid (exported)", GRID]] : []),
  ];
  $("key-up").innerHTML = key(kinds(), below.length ? "Above the line, what the home used, from:" : "What the home used, in kWh, from:");
  $("key-down").innerHTML = below.length ? key(below, "Below the line, solar that went to:") : "";
  columns(
    $("use"),
    groups.map(({ label, name, t, any }) => ({
      label,
      up: [[t.Sh, SOLAR], [t.Bh, BATTERY], [t.Gh, GRID]],
      down: [[t.Sb, BATTERY], [t.Es, GRID]],
      tip: !any
        ? ""
        : [
            name,
            ...(t.ok
              ? [
                  `Home use ${num(t.H)} kWh`,
                  ...kinds(sameMix(t)).filter((x) => has("S") || x[0] !== "Solar").map(([kind, , kwh]) => `  ${kind.toLowerCase()} ${num(kwh)}`),
                  ...(has("S") && hasBattery() ? [`Solar to battery ${num(t.Sb)} kWh`] : []),
                  ...(has("E") ? [`Solar exported ${num(t.Es)} kWh`] : []),
                ]
              : []),
            ...(t.known < t.hours ? [`Data for ${t.known} of ${plural(t.hours, "hour")}`] : []),
            ...(t.disagree ? [`Readings do not fit together in ${plural(t.disagree, "hour")}`] : []),
          ].join("\n"),
    })),
    { height: 260, label: shown.period === "Year" ? 30 : 26 },
  );
  const cells = [
    ["From solar", "Sh", has("S")], ["From battery", "Bh", hasBattery()], ["From grid", "Gh", true], ["Home use", "H", true],
    ["Solar stored", "Sb", has("S") && hasBattery()], ["Solar exported", "Es", has("S") && has("E")],
  ].filter(([, , there]) => there);
  $("use-table").innerHTML = table(
    ["kWh", ...cells.map(([name]) => name), ...(prices.length ? ["Net cost"] : []), "Hours with data"],
    groups.filter((x) => x.any).map(({ name, t }) => [
      name, ...cells.map(([, part]) => (t.ok ? num(t[part]) : "–")),
      ...(prices.length ? [t.known ? money(t.cost - t.income) : "–"] : []), `${t.known} of ${t.hours}`,
    ]),
  );
  drawLoads(rows, at);
}

function drawLoads(rows, at) {
  $("loads").hidden = !loads.length;
  if (!loads.length) return;
  $("loads-when").textContent = `${at.title}, kWh`;
  const { named: measured, rest } = calc.uses(rows, loads);
  const all = measured.map((use, i) => ({ ...use, name: loads[i].name })).sort((a, b) => b.kwh - a.kwh);
  all.push({ ...rest, name: "Not measured" });
  const most = Math.max(...all.map((use) => use.kwh), NOTHING);
  $("loads-list").innerHTML = all
    .map((use) => {
      const words = list(kinds(use.parts).map(([kind, , kwh]) => `${kind.toLowerCase()} ${num(kwh)}`));
      const bar = use.parts
        .map((kwh, i) => (kwh > 0.005 ? `<i style="width:${(100 * kwh) / most}%;--c:${[SOLAR, BATTERY, GRID][i]}"></i>` : ""))
        .join("");
      return `<div class="load"><span>${esc(use.name)}</span><div class="bar" role="img" aria-label="${esc(words)} kWh" title="${esc(words)} kWh">${bar}</div><b>${num(use.kwh)}</b></div>`;
    })
    .join("");
  const silent = all.filter((use) => use.missing).map((use) => `${use.name} (${plural(use.missing, "hour")})`);
  $("loads-gaps").textContent = silent.length
    ? `No reading from ${list(silent)}. What ${silent.length === 1 ? "it" : "they"} used then is part of "Not measured".`
    : "";
}

// ---- Solar ------------------------------------------------------------------------------------

const PARTS = ["Year", "Q1", "Q2", "Q3", "Q4"];
let drawingSolar = 0;
async function drawSolar() {
  $("solar").hidden = !has("S");
  if (!has("S")) return;
  const turn = ++drawingSolar;
  const { by, year } = shown;
  // Months and quarters are of a whole year; hours and weeks can be of one quarter.
  const part = by === "Hour" || by === "Week" ? shown.part : "Year";
  const quarter = part === "Year" ? null : Number(part[1]) - 1;
  const from = quarter === null ? `${year}-01-01` : calc.addMonths(`${year}-01-01`, quarter * 3);
  const to = calc.addDays(calc.addMonths(from, quarter === null ? 12 : 3), -1);
  const pick = (name) => (value) => {
    shown[name] = value;
    drawSolar();
  };
  choices($("by"), ["Hour", "Week", "Month", "Quarter"], by, pick("by"));
  choices($("part"), PARTS, part, pick("part"));
  $("part").hidden = by === "Month" || by === "Quarter";
  $("year").textContent = year;
  $("year-earlier").disabled = `${year}-01-01` <= oldest;
  $("year-later").disabled = String(year) >= today.slice(0, 4);
  $("solar").classList.add("reading");
  try {
    await read(calc.months(from, to));
  } catch (error) {
    if (turn === drawingSolar) failed(error);
    return;
  }
  if (turn !== drawingSolar) return;
  $("solar").classList.remove("reading");
  const rows = between(from, to);
  const title = quarter === null ? String(year) : `${part} ${year}`;
  const t = calc.sum(rows);
  const kept = calc.notExported(t);
  const how = [`${num(t.Sh)} kWh used directly`, ...(hasBattery() ? [`${num(t.Sb)} kWh stored in the battery`] : [])];
  $("solar-say").textContent =
    kept === null
      ? `No solar was recorded in ${title}.`
      : has("E")
        ? `In ${title}, ${percent(kept)} of the solar was not exported: ${list(how)}. ${num(t.Es)} kWh was exported.`
        : `In ${title}, ${num(t.of.S)} kWh of solar was made.`;
  $("solar-gaps").innerHTML = solarGaps(t).map((text) => `<li>${esc(text)}</li>`).join("");

  let groups;
  if (by === "Hour") {
    const hours = new Map(calc.group(rows, (row) => row.hour));
    groups = Array.from({ length: 24 }, (_, h) => [String(h), `${clock(h)} – ${clock(h + 1)}, average day`, hours.get(h) || []]);
    // The night is left out, not the same hours every time: some homes have light at 4.
    const lit = groups.map(([, , some]) => calc.sum(some).S > NOTHING);
    groups = groups.slice(Math.max(0, lit.indexOf(true)), lit.lastIndexOf(true) + 1);
  } else if (by === "Week") {
    groups = calc.group(rows, (row) => calc.monday(row.date)).map(([week, some]) => [short(week), `Week of ${short(week)}`, some]);
  } else if (by === "Month") {
    groups = buckets("Year", { from, to }, rows);
  } else {
    const quarters = new Map(calc.group(rows, (row) => Math.floor((Number(row.date.slice(5, 7)) - 1) / 3)));
    groups = [0, 1, 2, 3].map((q) => [`Q${q + 1}`, `Q${q + 1} ${year}`, quarters.get(q) || []]);
  }
  const data = groups.map(([label, name, some]) => {
    const t = calc.sum(some);
    // An average day is over the days that have this hour, not over those with no reading.
    const over = by === "Hour" ? Math.max(1, t.ok) : 1;
    const each = (kwh) => kwh / over;
    const kept = each(t.of.S) > NOTHING ? calc.notExported(t) : null;
    return { label, name, t, each, kept };
  });
  $("solar-unit").textContent =
    (by === "Hour" ? `Average day in ${title}, kWh per hour.` : `${title}, kWh per ${by.toLowerCase()}.`) +
    (has("E") ? " The percentage is the share that was not exported." : "");
  $("key-solar").innerHTML = key([
    ["Used directly", SOLAR],
    ...(hasBattery() ? [["Stored in the battery", BATTERY]] : []),
    ...(has("E") ? [["Exported", GRID]] : []),
  ]);
  $("solar-chart").innerHTML = "";
  columns(
    $("solar-chart"),
    data.map(({ label, name, t, each, kept }) => ({
      label,
      cap: kept === null || !has("E") ? "" : percent(kept),
      up: [[each(t.Sh), SOLAR], [each(t.Sb), BATTERY], [each(t.Es), GRID]],
      tip: [
        name,
        kept === null ? "Almost no solar" : has("E") ? `${percent(kept)} not exported` : "",
        `Solar ${num(each(t.of.S))} kWh`,
        `  used directly ${num(each(t.Sh))}`,
        ...(hasBattery() ? [`  stored ${num(each(t.Sb))}`] : []),
        ...(has("E") ? [`  exported ${num(each(t.Es))}`] : []),
        ...(t.ok < t.hours ? [`Data for ${t.ok.toLocaleString("en-GB")} of ${plural(t.hours, "hour")}`] : []),
      ].filter(Boolean).join("\n"),
    })),
    { height: 240, top: 24, label: by === "Week" ? 50 : 28, cap: 40 },
  );
  const cells = [["Solar", (t) => t.of.S, true], ["Used directly", (t) => t.Sh, true], ["Stored", (t) => t.Sb, hasBattery()], ["Exported", (t) => t.Es, has("E")]].filter((cell) => cell[2]);
  $("solar-table").innerHTML = table(
    ["kWh", ...(has("E") ? ["Not exported"] : []), ...cells.map(([name]) => name), "Hours with data"],
    data.map(({ name, t, each, kept }) => [
      name, ...(has("E") ? [percent(kept)] : []), ...cells.map(([, of]) => num(each(of(t)))),
      `${t.ok.toLocaleString("en-GB")} of ${t.hours.toLocaleString("en-GB")}`,
    ]),
  );
  drawSwap(rows, title, t);
}

/** Exported and imported by hour of day: energy that left at noon and came back at night. */
function drawSwap(rows, title, t) {
  $("swap").hidden = !has("E") || !t.ok;
  if ($("swap").hidden) return;
  const covered = calc.coverable(rows);
  const could = calc.share(covered, t.of.I);
  $("swap-say").textContent =
    could === null
      ? `In ${title}, almost no energy was imported.`
      : `In ${title}, ${num(t.of.I)} kWh was imported. ${num(covered)} kWh of it (${percent(could)}) could have been covered by solar exported on the same day. This is an upper limit: it assumes that all of that use could move to other hours.`;
  const hours = new Map(calc.group(rows, (row) => row.hour));
  const data = Array.from({ length: 24 }, (_, h) => {
    const some = calc.sum(hours.get(h) || []);
    const over = Math.max(1, some.ok);
    return { h, out: some.Es / over, came: some.of.I / over };
  });
  columns(
    $("swap-chart"),
    data.map(({ h, out, came }) => ({
      label: String(h),
      up: [[out, GRID]],
      down: [[came, GRID]],
      tip: `${clock(h)} – ${clock(h + 1)}, average day\nSolar exported ${num(out)} kWh\nImported ${num(came)} kWh`,
    })),
    { height: 200, label: 26 },
  );
  $("swap-table").innerHTML = table(
    ["Average day, kWh", "Solar exported", "Imported"],
    data.map(({ h, out, came }) => [`${clock(h)} – ${clock(h + 1)}`, num(out), num(came)]),
  );
}

// ---- Running ----------------------------------------------------------------------------------

function notices(all) {
  $("notices").innerHTML = all.map((text) => `<p class="notice">${esc(text)}</p>`).join("");
}
let standing = [];
function failed(error) {
  notices([...standing, `The energy history could not be read: ${error.message}`]);
  for (const id of ["totals", "loads", "solar"]) $(id).classList.remove("reading");
}

async function readHome() {
  home = await irori.home();
  states.clear();
  for (const state of home.states) states.set(state.entity_id, state);
}

let ready = false;
async function start() {
  const { notices: found, blocked } = choose();
  standing = found;
  notices(standing);
  for (const id of ["totals", "loads", "solar"]) $(id).hidden = blocked;
  drawNow();
  ready = !blocked;
  if (blocked) return;
  known.clear();
  await when();
  shown.date ??= today;
  shown.year ??= today.slice(0, 4);
  await drawTotals();
  await drawSolar();
}

/** Reads the months that can still change, and draws them. */
async function refresh() {
  if (!ready || document.hidden) return;
  try {
    const was = await when();
    // Left open overnight on "Today", or over New Year: it follows.
    if (shown.date === was) shown.date = today;
    if (shown.year === was.slice(0, 4)) shown.year = today.slice(0, 4);
    // The month of yesterday as well: its last night may only have ended now.
    for (const month of new Set([calc.monthOf(today), calc.monthOf(calc.addDays(today, -1)), calc.monthOf(was)])) known.delete(month);
    notices(standing);
    await drawTotals();
    await drawSolar();
  } catch (error) {
    failed(error);
  }
}

$("earlier").addEventListener("click", () => move(-1));
$("later").addEventListener("click", () => move(1));
$("year-earlier").addEventListener("click", () => {
  shown.year = String(Number(shown.year) - 1);
  drawSolar();
});
$("year-later").addEventListener("click", () => {
  shown.year = String(Number(shown.year) + 1);
  drawSolar();
});

try {
  const hello = await irori.ready();
  maySet = !!hello.can.settings;
  settings = await irori.settings();
  await readHome();
  irori.on("state", ({ entity_id, state }) => {
    states.set(entity_id, state);
    if (Object.entries(settings).some(([name, id]) => id === entity_id && /_power$|_level$/.test(name))) drawNow();
  });
  // Entities came, went or were renamed. Most such changes have nothing to do with this page.
  const which = () => JSON.stringify([home.entities.map((e) => [e.id, e.name, e.capabilities]), home.devices.map((d) => [d.id, d.name])]);
  irori.on("changed", async () => {
    const was = which();
    await readHome();
    if (which() !== was) await start().catch(failed);
    else drawNow();
  });
  let width = innerWidth;
  addEventListener("resize", () => {
    if (innerWidth === width) return;
    width = innerWidth;
    drawNow();
    if (ready && today) {
      drawTotals();
      drawSolar();
    }
  });
  setInterval(refresh, REFRESH);
  setInterval(drawNow, 30_000);
  let left = 0;
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) left = Date.now();
    else if (Date.now() - left > REFRESH) refresh();
  });
  await start();
} catch (error) {
  failed(error);
}
