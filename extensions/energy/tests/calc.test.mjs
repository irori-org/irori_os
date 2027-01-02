import assert from "node:assert/strict";
import { test } from "node:test";
import * as calc from "../dashboard/calc.js";

const near = (a, b, why) => assert.ok(Math.abs(a - b) < 1e-9, `${why ?? ""} ${a} is not ${b}`);
const NAMES = Object.values(calc.MEASURED);
const SENSORS = Object.fromEntries(NAMES.map((name) => [name, { id: name, factor: 1 }]));
const LATER = Date.parse("2030-01-01T00:00:00Z");

/** Irori's answer for the hours from `from` to `to`, in a home whose offset is `offset(utc)` hours. */
function answer(from, to, value, { offset = () => 9, extra = [] } = {}) {
  const starts = [];
  const values = Object.fromEntries([...NAMES, ...extra].map((name) => [name, []]));
  for (let at = Date.parse(from); at < Date.parse(to); at += 3_600_000) {
    const hours = offset(at);
    const local = new Date(at + hours * 3_600_000).toISOString().slice(0, 19);
    const sign = hours < 0 ? "-" : "+";
    starts.push(`${local}${sign}${String(Math.abs(hours)).padStart(2, "0")}:00`);
    const row = value({ date: local.slice(0, 10), hour: Number(local.slice(11, 13)), at });
    for (const name of Object.keys(values)) values[name].push(name in row ? row[name] : 0);
  }
  return { per: "hour", starts, values };
}
const named = ({ S = 0, I = 0, E = 0, C = 0, D = 0, ...rest }) => ({
  solar_energy: S, grid_import_energy: I, grid_export_energy: E,
  battery_charged_energy: C, battery_discharged_energy: D, ...rest,
});
const inMonth = (value, more = {}) =>
  calc.month({
    first: "2026-03-01",
    hours: answer("2026-02-20T00:00:00Z", "2026-04-02T00:00:00Z", (at) => named(value(at)), more),
    sensors: SENSORS,
    now: LATER,
    ...more.month,
  });

test("every measured value is the sum of its parts, for random hours", () => {
  // A small generator of its own, so that a failure comes back.
  let seed = 1;
  const random = () => ((seed = (seed * 16807) % 2147483647) - 1) / 2147483646;
  let worked = 0;
  for (let n = 0; n < 200_000; n++) {
    const [S, I, E, C, D] = Array.from({ length: 5 }, () => (random() < 0.5 ? 0 : random() * 5));
    const p = calc.split({ S, I, E, C, D });
    if (S + I + D - E - C < -calc.ROUNDING || E > S + D + calc.ROUNDING) {
      assert.equal(p, null);
      continue;
    }
    assert.ok(p, JSON.stringify({ S, I, E, C, D }));
    if (S + I + D - E - C < 0 || E > S + D) continue; // within rounding: the sums are off by it
    worked++;
    for (const [key, value] of Object.entries(p)) assert.ok(value >= -1e-9, `${key} ${value}`);
    near(p.Sh + p.Sb + p.Es, S, "solar");
    near(p.Gh + p.Gb, I, "import");
    near(p.Sh + p.Bh + p.Gh, p.H, "home");
    near(p.Es + p.Eb, E, "export");
    // What went in and out of the battery in the same hour is in neither.
    const loop = D - p.Eb - p.Bh;
    assert.ok(loop >= -1e-9);
    near(p.Sb + p.Gb + loop, C, "charged");
  }
  assert.ok(worked > 100_000);
});

test("solar goes to the home first, then the battery, and the rest is exported", () => {
  const p = calc.split({ S: 4, I: 0.5, E: 1, C: 2, D: 0 });
  assert.deepEqual([p.H, p.Sh, p.Sb, p.Es, p.Gh, p.Gb], [1.5, 1.5, 1.5, 1, 0, 0.5]);
});

test("readings that disagree are counted and not split, and rounding is not a disagreement", () => {
  const rows = inMonth(({ date, hour }) => {
    if (date === "2026-03-02" && hour === 3) return { S: 1, E: 2 };
    if (date === "2026-03-02" && hour === 4) return { S: 1, E: 1.04 };
    if (date === "2026-03-02" && hour === 5) return { I: -1 };
    return { I: 1 };
  });
  const total = calc.sum(rows.filter((row) => row.date === "2026-03-02"));
  assert.deepEqual([total.hours, total.known, total.disagree, total.ok], [24, 24, 2, 22]);
  near(total.S, 2, "measured, also where it disagrees");
  near(total.of.S, 1);
  near(total.H, 21);
});

test("grid energy stays grid energy in the battery", () => {
  // Charged from the grid at night and used in the evening: nothing the home supplied itself.
  const night = inMonth(({ hour }) => (hour === 2 ? { I: 5, C: 5 } : hour === 20 ? { D: 4 } : { I: 0.1 }));
  const total = calc.sum(night);
  near(total.Bh, 4 * 31);
  near(total.BhS, 0);
  near(calc.selfSufficient(total), 0);
  // The same from solar: all of it, once the unknown content is gone.
  const day = calc.sum(inMonth(({ hour }) => (hour === 12 ? { S: 5, C: 5 } : hour === 20 ? { D: 4 } : { I: 0.1 })));
  near(day.BhS, 4 * 31);
  near(calc.notExported(day), 1);
});

test("a battery charged from both gives back both in proportion", () => {
  const rows = inMonth(({ hour }) =>
    hour === 2 ? { I: 2, C: 2 } : hour === 12 ? { S: 6, C: 6 } : hour === 20 ? { D: 7.2 } : {},
  );
  const total = calc.sum(rows.filter((row) => row.date === "2026-03-20"));
  near(total.BhS / total.Bh, 0.75);
});

test("a battery that wasn't used has unknown content, which counts as grid energy", () => {
  const rows = inMonth(({ date, hour }) => (date === "2026-03-05" && hour === 20 ? { D: 3 } : { I: 0.1 }));
  const total = calc.sum(rows);
  near(total.Bh, 3);
  near(total.BhS, 0);
});

test("a day has the same numbers however it was asked for", () => {
  const value = ({ at }) => {
    const x = (n) => Math.abs(Math.sin(at / 3.6e6 + n) * 3);
    return { S: x(1), I: x(2), C: Math.min(x(1), x(3)), D: 0.5 };
  };
  const one = (from, to, now) =>
    calc.month({
      first: "2026-03-01",
      hours: answer(from, to, (at) => named(value(at))),
      sensors: SENSORS,
      now,
    }).filter((row) => row.date === "2026-03-10");
  const whole = one("2026-01-01T00:00:00Z", "2026-12-31T00:00:00Z", LATER);
  const early = one("2026-02-21T14:00:00Z", "2026-04-01T00:00:00Z", Date.parse("2026-03-12T05:00:00Z"));
  assert.equal(whole.length, 24);
  assert.deepEqual(whole, early);
});

test("days of 23 and 25 hours", () => {
  // Berlin: summer time starts on 2026-03-29 at 01:00 UTC and ends on 2026-10-25 at 01:00 UTC.
  const offset = (at) =>
    at >= Date.parse("2026-03-29T01:00:00Z") && at < Date.parse("2026-10-25T01:00:00Z") ? 2 : 1;
  const hours = answer("2026-03-20T00:00:00Z", "2026-04-02T00:00:00Z", () => named({ I: 1 }), { offset });
  const march = calc.month({ first: "2026-03-01", hours, sensors: SENSORS, now: LATER });
  assert.equal(calc.sum(march.filter((row) => row.date === "2026-03-29")).hours, 23);
  const later = answer("2026-09-20T00:00:00Z", "2026-11-02T00:00:00Z", () => named({ I: 1 }), { offset });
  const october = calc.month({ first: "2026-10-01", hours: later, sensors: SENSORS, now: LATER });
  const day = october.filter((row) => row.date === "2026-10-25");
  assert.equal(calc.sum(day).hours, 25);
  near(calc.sum(day).I, 25);
  assert.equal(october[0].start, "2026-10-01T00:00:00+02:00");
  assert.equal(october.at(-1).start, "2026-10-31T23:00:00+01:00");
});

test("missing hours are missing, and the hour going on is not", () => {
  const rows = inMonth(
    ({ date, hour }) => (date === "2026-03-02" && hour >= 10 && hour !== 15 ? { I: null } : { I: 1 }),
    { month: { now: Date.parse("2026-03-02T05:30:00Z") } }, // 14:30 at home
  );
  const total = calc.sum(rows.filter((row) => row.date === "2026-03-02"));
  assert.deepEqual([total.hours, total.known], [14, 10]);
  assert.equal(rows.at(-1).hour, 14);
});

test("an inverter that is off at night made nothing, and any other gap is unknown", () => {
  const night = ({ hour }) => ({ S: hour < 6 || hour > 18 ? null : 1, E: hour < 6 || hour > 18 ? 0 : 0.5, I: 0.2 });
  const total = calc.sum(inMonth(night).filter((row) => row.date === "2026-03-10"));
  assert.deepEqual([total.hours, total.ok], [24, 24]);
  const last = calc.sum(inMonth(night).filter((row) => row.date === "2026-03-31"));
  assert.deepEqual([last.hours, last.ok], [24, 24]);
  // This evening: the gap is still open. 22:30 at home.
  const now = { month: { now: Date.parse("2026-03-10T13:30:00Z") } };
  assert.equal(calc.sum(inMonth(night, now)).ok, 9 * 24 + 23);
  const noon = calc.sum(inMonth(({ hour }) => ({ S: hour === 12 ? null : 0, I: 1 })));
  assert.equal(noon.hours - noon.known, 31);
  // Irori itself was stopped: nothing was read, so the night is unknown too.
  const stopped = calc.sum(inMonth(({ hour }) => (hour < 6 ? { S: null, I: null } : { I: 1 })));
  assert.equal(stopped.hours - stopped.known, 31 * 6);
});

test("how much a battery gives back", () => {
  const charged = { id: "c", factor: 1 };
  const discharged = { id: "d", factor: 0.001 };
  const days = (n, c, d) => ({
    starts: Array.from({ length: n }, (_, i) => `${calc.addDays("2026-02-28", -i)}T00:00:00+09:00`),
    values: { c: Array(n).fill(c), d: Array(n).fill(d) },
  });
  const month = "2026-03-01";
  near(calc.efficiency(days(30, 10, 8500), charged, discharged, month), 0.85);
  near(calc.efficiency(days(19, 10, 8500), charged, discharged, month), 0.9);
  near(calc.efficiency(days(30, 10, 2000), charged, discharged, month), 0.7);
  near(calc.efficiency(days(30, 10, 12000), charged, discharged, month), 1);
  near(calc.efficiency(days(30, null, 8500), charged, discharged, month), 0.9);
  near(calc.efficiency(days(30, 10, 8500), charged, discharged, "2026-06-01"), 0.9);
});

test("prices: the newest plan alone, hours before all day, and ranges past midnight", () => {
  const prices = [
    { kind: "import", price: 30, from_date: "2026-01-01" },
    { kind: "import", price: 20, from_date: "2026-01-01", from_hour: 23, to_hour: 7 },
    { kind: "import", price: 40, from_date: "2026-04-01", from_hour: 8, to_hour: 22 },
    { kind: "export", price: 8.5, from_date: "2026-01-01" },
  ];
  const at = (date, hour, kind = "import") => calc.price(prices, kind, date, hour);
  assert.equal(at("2025-12-31", 12), null);
  assert.deepEqual([6, 7, 22, 23, 0].map((h) => at("2026-03-31", h)), [20, 30, 30, 20, 20]);
  assert.deepEqual([7, 8, 21, 22].map((h) => at("2026-04-01", h)), [null, 40, 40, null]);
  assert.equal(at("2027-01-01", 12, "export"), 8.5);
  assert.equal(calc.price([{ kind: "import", price: 0, from_date: "2026-01-01" }], "import", "2026-01-01", 1), 0);
  assert.equal(calc.price([{ kind: "import", price: 5, from_date: "2026-01-01", from_hour: 20, to_hour: null }], "import", "2026-01-01", 23), 5);
  assert.equal(calc.price(undefined, "import", "2026-01-01", 1), null);
});

test("the cost of an hour, and energy with no price", () => {
  const prices = [{ kind: "import", price: 30, from_date: "2026-03-10" }];
  const total = calc.sum(inMonth(({ hour }) => (hour === 12 ? { S: 2, E: 1 } : { I: 1 }), { month: { prices } }));
  near(total.cost, 22 * 23 * 30);
  near(total.income, 0);
  near(total.unpriced.import, 9 * 23);
  near(total.unpriced.export, 31);
});

test("what could have been covered is counted day by day", () => {
  const rows = inMonth(({ date, hour }) => {
    if (date === "2026-03-01") return hour === 12 ? { S: 5, E: 5 } : {};
    if (date === "2026-03-02") return hour === 20 ? { I: 4 } : {};
    if (date === "2026-03-03") return hour === 12 ? { S: 2, E: 2 } : hour === 20 ? { I: 3 } : {};
    return {};
  });
  near(calc.coverable(rows), 2);
});

test("appliances take the home's mix, and the rest is not measured", () => {
  const loads = [{ id: "car", factor: 1 }, { id: "fridge", factor: 0.001 }];
  const rows = inMonth(
    ({ date, hour }) =>
      date === "2026-03-01" && hour === 12 ? { S: 3, I: 1, car: 2, fridge: 500 }
      : date === "2026-03-01" && hour === 13 ? { I: 2, car: null, fridge: 500 }
      : {},
    { extra: ["car", "fridge"], month: { loads } },
  );
  const { named: [car, fridge], rest } = calc.uses(rows, loads);
  near(car.kwh, 2);
  assert.deepEqual(car.parts, [1.5, 0, 0.5]);
  assert.equal(car.missing, 1);
  near(fridge.kwh, 1);
  near(rest.kwh, 3);
  near(rest.parts.reduce((a, b) => a + b, 0), 3);
  // More on the plugs than in the home: never below 0.
  const over = inMonth(() => ({ I: 1, car: 2 }), { extra: ["car", "fridge"], month: { loads } });
  near(calc.uses(over, loads).rest.kwh, 0);
});

test("a home with only an import sensor", () => {
  const rows = calc.month({
    first: "2026-03-01",
    hours: answer("2026-02-20T00:00:00Z", "2026-04-02T00:00:00Z", () => named({ I: 1000, S: 99 })),
    sensors: { grid_import_energy: { id: "grid_import_energy", factor: 0.001 } },
    now: LATER,
  });
  const total = calc.sum(rows);
  near(total.H, 31 * 24);
  near(total.S, 0);
  assert.equal(calc.notExported(total), null);
  near(calc.selfSufficient(total), 0);
});

test("dates", () => {
  assert.equal(calc.addDays("2026-03-01", -1), "2026-02-28");
  assert.equal(calc.addMonths("2026-01-15", -1), "2025-12-01");
  assert.equal(calc.addMonths("2026-12-01", 1), "2027-01-01");
  assert.equal(calc.monday("2027-01-03"), "2026-12-28");
  assert.equal(calc.monday("2026-12-28"), "2026-12-28");
  assert.deepEqual(calc.months("2026-11-20", "2027-01-03"), ["2026-11-01", "2026-12-01", "2027-01-01"]);
  assert.deepEqual(["Wh", "MWh", "W", "m³"].map(calc.factor), [0.001, 1000, 0.001, null]);
});
