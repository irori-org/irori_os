// "Try Irori": a made-up past for every device, so its charts have something to show.
//
// Nothing here is recorded. A value is worked out from the time and the entity's id, so the day,
// the week and the year agree with each other, and a chart ends at the value on the screen. The
// same shapes come out for every visitor on the same day.
//
// `fake.js` uses this. Both are written into the page, this one first (`xtask/src/demo.rs`).
const demoHistory = (() => {
  "use strict";

  const MINUTE = 60_000;
  const HOUR = 60 * MINUTE;
  const DAY = 24 * HOUR;

  // --- Chance that comes out the same every time ---------------------------------------------

  /** A number from 0 to 1 that depends on `key` only. */
  function chance(key) {
    let hash = 2166136261;
    for (let i = 0; i < key.length; i += 1) hash = Math.imul(hash ^ key.charCodeAt(i), 16777619);
    hash = Math.imul(hash ^ (hash >>> 15), 2246822519);
    return ((hash ^ (hash >>> 13)) >>> 0) / 4294967296;
  }

  /** From -1 to 1, wandering to somewhere new every `every` milliseconds. */
  function drift(id, at, every) {
    const step = Math.floor(at / every);
    const part = at / every - step;
    const ease = part * part * (3 - 2 * part);
    const from = chance(`${id}/${every}/${step}`);
    const to = chance(`${id}/${every}/${step + 1}`);
    return (from + (to - from) * ease) * 2 - 1;
  }

  // --- The time of day, where the visitor is --------------------------------------------------

  function hourOf(at) {
    const date = new Date(at);
    return date.getHours() + date.getMinutes() / 60;
  }

  function midnight(at) {
    const date = new Date(at);
    date.setHours(0, 0, 0, 0);
    return date.getTime();
  }

  /** From -1 to 1, highest at `peak` o'clock. */
  const daily = (at, peak) => Math.cos(((hourOf(at) - peak) / 24) * 2 * Math.PI);
  /** From -1 in the middle of January to 1 in the middle of July. */
  const season = (at) => -Math.cos(((at / DAY - 15) / 365.25) * 2 * Math.PI);
  /** From 0 at night to 1 at noon. */
  const sun = (at) => Math.max(0, Math.sin(((hourOf(at) - 6.5) / 11) * Math.PI));
  /** How clear the sky is, from 0.35 to 1. */
  const clear = (at) => 0.675 + 0.325 * drift("sky", at, 5 * HOUR);
  /** 1 at the middle of a stretch of the day that is `wide` hours wide, falling to 0. */
  const around = (at, hour, wide) => Math.exp(-(((hourOf(at) - hour) / wide) ** 2));

  // --- Readings that have a shape of their own -------------------------------------------------

  const outside = (at) => 12 + 8 * season(at) + 3.5 * daily(at, 15) + 2.5 * drift("weather", at, 2 * DAY);
  const solar = (at) => 3400 * sun(at) * clear(at) * (0.8 + 0.2 * season(at));
  const grid = (at) =>
    Math.max(0, 320 + 900 * around(at, 7.5, 1.2) + 1700 * around(at, 19.5, 2) - 0.25 * solar(at)
      + 120 * drift("grid", at, 20 * MINUTE));
  /** Rain in an hour, mm: only from a dark sky. */
  const rain = (at) => 9 * Math.max(0, 0.5 - clear(at));
  /** What a day comes to, from its 24 hours. The day is the one `at` is in, or the next. */
  const whole = (of, sum) => {
    const days = new Map();
    return (at) => {
      const start = midnight(at);
      if (!days.has(start)) days.set(start, sum(Array.from({ length: 24 }, (_, hour) => of(start + (hour + 0.5) * HOUR))));
      return days.get(start);
    };
  };
  const added = (all) => all.reduce((sum, one) => sum + one, 0);
  const rainOf = whole(rain, added);
  const highOf = whole(outside, (all) => Math.max(...all));
  const lowOf = whole(outside, (all) => Math.min(...all));
  const energyOf = whole((at) => solar(at) / 1000, added);
  /** On for `on` of every `every` minutes, starting at a time of its own. */
  const cycling = (id, at, on, every) => (at / MINUTE + chance(id) * every) % every < on;
  const between = (at, from, to) => hourOf(at) >= from && hourOf(at) < to;

  /** What it would read at any time, whatever it read when the home was recorded. These are set
      when the page opens, so that solar panels don't make power at night. */
  const SET = new Map([
    ["sensor.outside_temperature", outside],
    ["sensor.garden_climate_sensor_temperature", (at) => outside(at) + 0.4 * drift("garden", at, HOUR)],
    ["sensor.soil_sensor_soil_temperature", (at) => 12 + 6 * season(at) + 0.8 * daily(at, 18)],
    ["sensor.garden_light_sensor_illuminance", (at) => 42000 * sun(at) * clear(at)],
    ["sensor.echonet_fe00000b02020202020202020202020202_027901_generating", solar],
    ["sensor.echonet_fe00000b03030303030303030303030303_028701_grid_power", grid],
    ["sensor.met_no_forecast_rain_today", rainOf],
    ["sensor.met_no_forecast_rain_tomorrow", (at) => rainOf(at + DAY)],
    ["sensor.met_no_forecast_high_today", highOf],
    ["sensor.met_no_forecast_high_tomorrow", (at) => highOf(at + DAY)],
    ["sensor.met_no_forecast_low_today", lowOf],
    ["sensor.met_no_forecast_low_tomorrow", (at) => lowOf(at + DAY)],
    ["sensor.forecast_solar_forecast_solar_energy_today", energyOf],
    ["sensor.forecast_solar_forecast_solar_energy_tomorrow", (at) => energyOf(at + DAY)],
  ]);

  /** The weather at a time, under the same sky as the solar panels and the thermometers. */
  function weather(at) {
    const sky = clear(at);
    const dry = sky < 0.6 ? "cloudy" : sky < 0.8 ? "partlycloudy" : sun(at) > 0 ? "sunny" : "clear-night";
    return {
      kind: "weather",
      condition: rain(at) > 0.1 ? "rainy" : dry,
      temperature: round(outside(at), 1),
      humidity: round(88 - 35 * sky - 6 * daily(at, 15), 0),
      pressure: round(1003 + 14 * sky, 0),
      wind_speed: round(Math.max(1, 11.5 + MOVES.wind_speed("wind", at)), 1),
      wind_bearing: round(230 + 40 * drift("bearing", at, 6 * HOUR), 0),
      cloud_coverage: round(100 * (1 - (sky - 0.35) / 0.65), 0),
    };
  }

  /** What is in each calendar, week after week: the day of the week from Sunday, when it starts
      and ends in hours, and what it is. Without hours it lasts all day. */
  const AGENDA = {
    "calendar.family": [
      [0, 12.5, 14.5, "Lunch with the grandparents"],
      [1, 16.5, 17.25, "Piano lesson"],
      [2, 18, 19.5, "Football practice"],
      [3, 17, 18, "Grocery delivery"],
      [4, 18, 19.5, "Football practice"],
      [5, 20, 22, "Film night"],
      [6, 10, 11.5, "Swimming"],
    ],
    "calendar.waste_collection": [
      [2, null, null, "Recycling"],
      [5, null, null, "General waste"],
    ],
  };

  /** What a calendar says at a time: the event on then and the one after it, or the next one. */
  function calendar(id, at) {
    const two = (number) => String(number).padStart(2, "0");
    const clock = (hour) => `${two(Math.floor(hour))}:${two((hour % 1) * 60)}:00`;
    const day = (days, hour = 0) => {
      const date = new Date(midnight(at));
      date.setDate(date.getDate() + days);
      date.setHours(0, hour * 60);
      return date;
    };
    const named = (date) => `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())}`;
    // Today and the week after it, in order.
    const coming = Array.from({ length: 9 }, (_, days) =>
      AGENDA[id].filter(([weekday]) => weekday === day(days).getDay()).map(([, from, to, summary]) => ({
        begins: day(days, from ?? 0).getTime(),
        ends: (from == null ? day(days + 1) : day(days, to)).getTime(),
        event: from == null
          ? { summary, start: named(day(days)), end: named(day(days + 1)) }
          : { summary, start: named(day(days)), start_time: clock(from), end: named(day(days)), end_time: clock(to) },
      }))).flat().filter(({ ends }) => ends > at);
    const [first, second] = coming;
    const on = first.begins <= at;
    return { kind: "calendar", on, event: first.event, ...(on && { next: second.event }) };
  }

  /** What isn't a number and still depends on the time. Null for everything else. */
  function timed({ id }) {
    if (id in AGENDA) return (at) => calendar(id, at);
    return id === "weather.met_no_forecast_weather" ? weather : null;
  }

  /** The same, for readings that keep the value they were recorded with and only have a past. */
  const WAS = new Map([
    ["sensor.fridge_plug_power", (at) => (cycling("fridge", at, 16, 48) ? 92 + 4 * drift("fridge", at, 5 * MINUTE) : 3)],
    ["sensor.dishwasher_plug_power", (at) =>
      (between(at, 20.5, 22) ? (cycling("dishes", at, 14, 35) ? 1880 : 65) : 0.8)],
    ["sensor.power", (at) => (between(at, 10, 11.5) ? (cycling("wash", at, 12, 40) ? 1950 : 240) : 1.2)],
    ["sensor.tplink_02_00_00_00_00_01_power", (at) => (between(at, 20, 23) ? 80.5 : 0)],
    ["sensor.tplink_02_00_00_00_00_01_current", (at) => (between(at, 20, 23) ? 0.412 : 0)],
    ["sensor.tplink_02_00_00_00_00_03_outlet1_power", (at) => (between(at, 14, 14.4) ? 38 : 0)],
  ]);

  // A print that is at 40 % began this long before the page was opened.
  const PRINTING_FOR = 50 * MINUTE;
  const PRINT = {
    bed_temperature: { warm: 60, cold: 23 },
    nozzle_temperature: { warm: 219.5, cold: 24 },
    progress: { to: 40 },
    layer: { to: 48 },
    remaining_time: { from: 125, to: 75 },
  };

  // --- Readings that move around the value they have -------------------------------------------

  /** How a kind of reading moves, in its own unit. */
  const MOVES = {
    temperature: (id, at) => 0.7 * daily(at, 17) + 0.35 * drift(id, at, 3 * HOUR) + 0.8 * season(at),
    humidity: (id, at) => -3 * daily(at, 16) + 4 * drift(id, at, 5 * HOUR),
    moisture: (id, at) => 9 * drift(id, at, 3 * DAY) - 1.5 * daily(at, 16),
    co2: (id, at) => 260 * around(at, 21.5, 3) + 120 * around(at, 7.8, 1.2) + 45 * drift(id, at, 40 * MINUTE),
    pm1: (id, at) => 5 * around(at, 19, 0.9) + 1.5 * drift(id, at, HOUR),
    pm25: (id, at) => 9 * around(at, 19, 0.9) + 2 * drift(id, at, HOUR),
    pm10: (id, at) => 11 * around(at, 19, 0.9) + 3 * drift(id, at, HOUR),
    wind_speed: (id, at) => 7 * drift(id, at, 2 * HOUR) + 3 * daily(at, 14),
    voltage: (id, at) => 1.2 * drift(id, at, 30 * MINUTE) - 0.8 * around(at, 19.5, 2),
    // A battery empties over months, so it was fuller before.
    battery: (id, at) => -at / (9 * DAY),
  };
  // Left when nothing better is known: a few percent of the value it has.
  const wander = (id, at, value) => Math.abs(value) * 0.04 * drift(id, at, 2 * HOUR);

  /** Things that hold still for longer than a day, whatever their kind says. */
  const STILL = /sensitivity|_detection$|desiccant|odour|litter_|total_layers|planned|uptime|_disk$/;

  // --- Counters --------------------------------------------------------------------------------

  /** How much a counter goes up in an hour, at a time of day. */
  function perHour(id, at) {
    if (id.includes("energy_generat")) return solar(at) / 1000;
    if (id.includes("energy_to_the")) return (0.5 * solar(at)) / 1000;
    if (id.includes("energy_from_th")) return grid(at) / 1000;
    if (id.includes("fridge")) return 0.034 + 0.006 * drift(id, at, 3 * HOUR);
    if (id.includes("dishwasher")) return between(at, 20.5, 22) ? 0.7 : 0.001;
    if (id.includes("_fed_today")) return between(at, 8, 9) || between(at, 18, 19) ? 20 : 0;
    if (id.includes("_uses_today")) return chance(`${id}/${Math.floor(at / HOUR)}`) < 0.2 ? 1 : 0;
    return 0.06 + 0.12 * around(at, 20, 2.5);
  }

  /** How much it went up between two times. */
  function rise(id, from, to) {
    let sum = 0;
    for (let at = from; at < to; at += 5 * MINUTE) sum += perHour(id, at) / 12;
    return sum;
  }

  // --- One reading at one time -----------------------------------------------------------------

  const decimals = (value) => (String(value).split(".")[1] ?? "").length;
  const round = (value, places) => Number(value.toFixed(places));

  /** A function that says what a measurement read at a time. `now` is when it reads `value`. */
  function reading({ id, capabilities }, value, now) {
    const places = Math.min(2, decimals(value));
    const own = SET.get(id) ?? WAS.get(id);
    if (own) return (at) => round(own(at), id.includes("temperature") ? 1 : places);
    const print = id.includes("bambu") && PRINT[id.split("0000000001_")[1]];
    if (print) {
      const began = now - PRINTING_FOR;
      return (at) => {
        const done = Math.max(0, Math.min(1, (at - began) / PRINTING_FOR));
        if ("warm" in print) {
          return round(print.cold + (print.warm - print.cold) * Math.min(1, done * 10), places);
        }
        const from = print.from ?? 0;
        return done === 0 ? 0 : round(from + (print.to - from) * done, 0);
      };
    }
    if (STILL.test(id) || value === 0) return () => value;
    const kind = capabilities.device_class;
    const move = MOVES[kind] ?? ((name, at) => wander(name, at, value));
    // What it moved by at `now`, taken off again, so it ends at the value it has.
    const at0 = move(id, now);
    const top = capabilities.unit === "%" ? 100 : Infinity;
    // Outdoor air has about 420 ppm of carbon dioxide; a signal's strength is below zero.
    const least = kind === "co2" ? 420 : kind === "temperature" || value < 0 ? -Infinity : 0;
    return (at) => round(Math.max(least, Math.min(top, value + move(id, at) - at0)), places);
  }

  // --- Things that are one way for a while, then the other ---------------------------------------

  /** `count` short spells between breakfast and bedtime: when each starts and lasts, in hours. */
  function nowAndThen(id, day, count, least, most) {
    return Array.from({ length: count }, (_, i) => {
      const key = `${id}/${day}/${i}`;
      const slot = 16 / count;
      return [7 + slot * (i + 0.7 * chance(key)), least + (most - least) * chance(`${key}/long`)];
    });
  }

  /** When an entity is on, open or busy on one day, in hours from midnight. Null: it never is. */
  function spells({ id, capabilities }, day) {
    const late = (hour) => hour + 0.7 * chance(`${id}/${day}/${hour}`);
    const kind = capabilities.kind;
    switch (kind === "binary_sensor" || kind === "cover" ? `${kind}.${capabilities.device_class}` : kind) {
      case "light":
        return [[late(6.8), 0.8], [late(17.6), 4 + chance(`${id}/${day}`)]];
      case "switch":
        // A fridge or a router is never switched off.
        return /fridge|outlet2|relay|fan_plug/.test(id) ? null : [[late(18), 4]];
      case "binary_sensor.motion":
      case "binary_sensor.vibration":
      case "camera":
        return nowAndThen(id, day, 9, 0.02, 0.1);
      case "binary_sensor.occupancy":
        return nowAndThen(id, day, 5, 0.2, 0.9);
      case "binary_sensor.door":
        return nowAndThen(id, day, 5, 0.01, 0.06);
      case "binary_sensor.heat":
      case "binary_sensor.running":
        return nowAndThen(id, day, 4, 0.2, 0.7);
      case "lock":
        return [[late(7.9), 0.06], [late(12.5), 0.05], [late(17.5), 0.06]];
      case "cover.garage":
        return [[late(7.9), 0.12], [late(17.5), 0.12]];
      case "cover.curtain":
        return [[late(7), 14.5]];
      case "cover.awning":
        return season(day) > 0 ? [[late(12), 4]] : null;
      case "media_player":
        return [[late(7), 0.6], [late(18.8), 3]];
      case "vacuum":
        return [[late(10), 0.8]];
      default:
        return null;
    }
  }

  /** The value an entity has during a spell, or between two. */
  function during(value, active) {
    switch (value.kind) {
      case "light":
      case "switch":
      case "binary_sensor":
        return { ...value, on: active };
      case "lock":
        return { ...value, state: active ? "unlocked" : "locked" };
      case "cover":
        return { ...value, state: active ? "open" : "closed", position: active ? 100 : 0 };
      case "camera":
        return { ...value, state: active ? "recording" : "idle" };
      case "vacuum":
        return { ...value, activity: active ? "cleaning" : "docked" };
      case "media_player": {
        const { title, ...idle } = value;
        return active ? { ...value, state: "playing" } : { ...idle, state: "idle" };
      }
      default:
        return value;
    }
  }

  // --- What `fake.js` asks ----------------------------------------------------------------------

  /** What the state should be when the page opens at `now`: the value for this time of day, and
      for what isn't a number, some minutes since it became so. */
  function opening(entity, state, now) {
    const by = timed(entity);
    if (by) {
      const changed = past(by, now - DAY, now).at(-1).at;
      // It may have changed since the snapshot last heard of it, and then it was heard of then.
      const since = (time) => (Date.parse(time) < Date.parse(changed) ? changed : time);
      return { ...state, state: by(now), last_changed: changed, last_updated: since(state.last_updated), last_reported: since(state.last_reported) };
    }
    const set = SET.has(entity.id);
    if (set) return { ...state, state: { ...state.state, value: reading(entity, state.state.value, now)(now) } };
    if (!state.state || typeof state.state.value === "number") return state;
    const ago = MINUTE * (4 + 40 * chance(`${entity.id}/ago`));
    return { ...state, last_changed: new Date(now - ago).toISOString() };
  }

  /** Each value `by` gives from one time to another, and when it began. */
  function past(by, from, now) {
    const found = [];
    for (let at = Math.ceil(from / (15 * MINUTE)) * 15 * MINUTE; at <= now; at += 15 * MINUTE) {
      const then = by(at);
      if (JSON.stringify(found.at(-1)?.then) !== JSON.stringify(then)) found.push({ at: new Date(at).toISOString(), then });
    }
    return found;
  }

  /** The day before `state`, the one it had when the page opened: its changes, oldest first,
      and then itself. */
  function day(entity, state, now) {
    const value = state.state;
    if (!value) return [];
    const from = now - DAY;
    const until = Date.parse(state.last_changed);
    const said = [];
    const say = (at, then) => {
      if (at < from || at >= until) return;
      if (said.length && JSON.stringify(said.at(-1).state) === JSON.stringify(then)) return;
      const stamp = new Date(at).toISOString();
      said.push({ ...state, state: then, last_changed: stamp, last_updated: stamp, last_reported: stamp });
    };
    const by = timed(entity);
    if (by) {
      for (const { at, then } of past(by, from, now)) say(Date.parse(at), then);
    } else if (value.kind === "sensor" && typeof value.value === "number") {
      const total = entity.capabilities.state_class === "total_increasing";
      const read = total ? counted(entity, value.value, now) : reading(entity, value.value, now);
      for (let at = from; at < now; at += 5 * MINUTE) say(at, { ...value, value: read(at) });
    } else if (value.kind === "climate" || value.kind === "water_heater") {
      const move = (at) => MOVES.temperature(entity.id, at);
      for (let at = from; at < now; at += 20 * MINUTE) {
        const warmth = round(value.current_temperature + move(at) - move(now), 1);
        say(at, { ...value, current_temperature: warmth });
      }
    } else {
      const active = [now - DAY, now].flatMap((at) => {
        const start = midnight(at);
        return (spells(entity, start) ?? []).map(([hour, long]) => [start + hour * HOUR, start + (hour + long) * HOUR]);
      });
      if (active.length) say(from, during(value, active.some(([on, off]) => on <= from && from < off)));
      for (const [on, off] of active) {
        say(on, during(value, true));
        say(off, during(value, false));
      }
      // The last of them may have left it as it is now: then it has been so since.
      if (said.length > 1 && JSON.stringify(said.at(-1).state) === JSON.stringify(value)) said.pop();
    }
    return [...said, state];
  }

  /** What a counter read at a time. One that counts a day starts again at midnight. */
  function counted({ id }, value, now) {
    const places = Math.min(2, decimals(value));
    if (!id.includes("_today")) {
      // Counted back from now once, and looked up after.
      const steps = [value];
      return (at) => {
        const back = Math.max(0, Math.ceil((now - at) / (5 * MINUTE)));
        while (steps.length <= back) {
          steps.push(steps.at(-1) - perHour(id, now - steps.length * 5 * MINUTE) / 12);
        }
        return round(Math.max(0, steps[back]), Math.max(places, 2));
      };
    }
    const today = midnight(now);
    const sofar = rise(id, today, now);
    return (at) => {
      const start = midnight(at);
      const full = rise(id, start, at);
      return round(start === today && sofar > 0 ? (value * full) / sofar : full, places);
    };
  }

  /** Hourly points from `since`: the average of a measurement, or what a counter went up by. */
  function hours(entity, state, since, now) {
    const { state_class: kept } = entity.capabilities;
    const value = state.state?.value;
    if (!kept || typeof value !== "number") return [];
    const read = kept === "total_increasing" ? null : reading(entity, value, now);
    const points = [];
    const first = Math.ceil(Math.max(since, now - 366 * DAY) / HOUR) * HOUR;
    for (let at = first; at + HOUR <= now; at += HOUR) {
      const start = new Date(at).toISOString();
      if (read) {
        const seen = [7, 22, 37, 52].map((minute) => read(at + minute * MINUTE));
        const mean = seen.reduce((sum, one) => sum + one, 0) / seen.length;
        points.push({ start, value: round(mean, 2), min: Math.min(...seen), max: Math.max(...seen) });
      } else {
        points.push({ start, value: round(perHour(entity.id, at + HOUR / 2), 3) });
      }
    }
    return points;
  }

  return { opening, day, hours };
})();
