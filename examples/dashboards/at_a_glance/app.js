// The whole home in two tabs: rooms and climate, then cameras, locks and doors. It names no
// entity of its own, so it fits any home: what it shows comes from the rooms, the kinds of
// entity and what each one says about itself. It reads only what dashboard.toml lets it.
import { irori } from "/irori/v1/irori.js";

const $ = (id) => document.getElementById(id);
const states = new Map();
let home = { entities: [], devices: [], areas: [], states: [] };

// ---- The home ----------------------------------------------------------------------------

const kind = (entity) => entity.id.split(".")[0];
const cls = (entity) => entity.capabilities?.device_class;
const value = (entity) => states.get(entity.id)?.state ?? null;
const available = (entity) => states.get(entity.id)?.availability === "available";
const isOn = (entity) => value(entity)?.on === true;

const deviceOf = (entity) => home.devices.find((device) => device.id === entity.device_id);
const areaOf = (entity) => entity.area_id ?? deviceOf(entity)?.area_id ?? "";
const areaName = (entity) => home.areas.find((area) => area.id === areaOf(entity))?.name ?? "";

/** A sensor is often called just "Motion" or "Contact": then its device says which one it is. */
function nameOf(entity) {
  const device = deviceOf(entity)?.name;
  return device && kind(entity) !== "light" ? device : entity.name;
}

const OPENINGS = ["door", "window", "opening", "garage_door"];
const HAZARDS = ["smoke", "gas", "carbon_monoxide", "moisture", "tamper"];
const MOVEMENT = ["motion", "occupancy", "presence", "vibration"];
// The covers that let somebody in. The others belong with the rooms.
const ENTRANCES = ["garage", "gate", "door"];

const all = (...kinds) => home.entities.filter((e) => !e.entity_category && kinds.includes(kind(e)));
const binary = (classes) => all("binary_sensor").filter((e) => classes.includes(cls(e)));
const entrances = () => all("cover").filter((e) => ENTRANCES.includes(cls(e)));

/** What says whether the home is safe. */
const watched = () => [...binary(HAZARDS), ...binary(OPENINGS), ...all("lock"), ...entrances()];

/** What somebody should look at: a door left open, a lock undone, water where there is none, and
    whatever can't be reached or has never said how it is. One that can't be reached keeps the last
    value it had, which may not be true now. */
function alerts() {
  const out = [];
  for (const e of binary(HAZARDS)) if (isOn(e)) out.push({ text: nameOf(e), urgent: true });
  for (const e of watched()) {
    if (!available(e)) out.push({ text: `${nameOf(e)} not responding` });
    else if (!value(e)) out.push({ text: `${nameOf(e)} state unknown` });
  }
  for (const e of all("lock")) if (available(e) && value(e) && value(e).state !== "locked") out.push({ text: `${nameOf(e)} unlocked` });
  for (const e of entrances()) if (available(e) && value(e) && value(e).state !== "closed") out.push({ text: `${nameOf(e)} open` });
  for (const e of binary(OPENINGS)) if (available(e) && isOn(e)) out.push({ text: `${nameOf(e)} open` });
  return out;
}

// ---- Drawing -------------------------------------------------------------------------------

const ICONS = {
  light: "M9 18h6M10 21h4M12 3a6 6 0 0 0-3.6 10.8c.7.6 1.1 1.3 1.1 2.2h5c0-.9.4-1.6 1.1-2.2A6 6 0 0 0 12 3z",
  switch: "M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4",
  media_player: "M4 5h16v11H4zM9 20h6",
  cover: "M4 4h16M6 4v13M18 4v13M6 8h12M6 12h12M6 16h12",
  lock: "M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 0 1 7 0v3",
  unlocked: "M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 0 1 6.8-1.2",
  door: "M6 21V4h12v17M4 21h16M14.5 12.5v.01",
  motion: "M12 12v.01M8.5 8.5a5 5 0 0 0 0 7M15.5 8.5a5 5 0 0 1 0 7M5.5 5.5a9.2 9.2 0 0 0 0 13M18.5 5.5a9.2 9.2 0 0 1 0 13",
  hazard: "M12 4l9 16H3zM12 10v4M12 17v.01",
  shield: "M12 3l7.5 3v5.5c0 4.6-3.2 8-7.5 9.5-4.3-1.5-7.5-4.9-7.5-9.5V6zM9 12l2.2 2.2L15.2 10",
};

/** An element: its attributes, `on…` for what a press does, then what is in it. */
function h(tag, attributes = {}, ...inside) {
  const element = document.createElement(tag);
  for (const [name, given] of Object.entries(attributes)) {
    if (name.startsWith("on")) element.addEventListener(name.slice(2), given);
    else if (given === true) element.setAttribute(name, "");
    else if (given !== false && given != null) element.setAttribute(name, given);
  }
  element.append(...inside.filter((child) => child != null));
  return element;
}

const SVG = "http://www.w3.org/2000/svg";
function svg(attributes, ...paths) {
  const element = document.createElementNS(SVG, "svg");
  for (const [name, given] of Object.entries(attributes)) element.setAttribute(name, given);
  for (const [d, className] of paths) {
    const path = document.createElementNS(SVG, "path");
    path.setAttribute("d", d);
    if (className) path.setAttribute("class", className);
    element.append(path);
  }
  return element;
}
const icon = (name) => svg({ viewBox: "0 0 24 24", "aria-hidden": "true", class: "icon" }, [ICONS[name]]);

// What to redraw when an entity changes. Cards stay where they are and only their words and
// colours change, so a press keeps its focus and a colour can fade.
const watchers = new Map();
function watch(entities, redraw) {
  for (const { id } of entities) {
    if (!watchers.has(id)) watchers.set(id, new Set());
    watchers.get(id).add(redraw);
  }
  redraw();
}

function show(problem) {
  $("trouble").hidden = !problem;
  $("trouble").textContent = problem ?? "";
}

/** Sends a command, and answers whether it was taken. */
async function tell(entity, command, data) {
  show(null);
  try {
    await irori.command(entity.id, command, data);
    return true;
  } catch (error) {
    show(`${nameOf(entity)}: ${error.message ?? error}`);
    return false;
  }
}

const degrees = (number) => (typeof number === "number" ? `${number.toFixed(1)}°` : "–");

function ago(entity) {
  const since = Date.parse(states.get(entity.id)?.last_changed ?? "");
  if (Number.isNaN(since)) return "";
  const minutes = Math.max(0, Math.round((Date.now() - since) / 60_000));
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  if (minutes < 48 * 60) return `${Math.round(minutes / 60)} h ago`;
  return `${Math.round(minutes / 1440)} days ago`;
}

// ---- The last day as a line --------------------------------------------------------------------

const days = new Map();
/** An entity's last day as [time, number], asked for once and kept for ten minutes. */
function dayOf(entity) {
  const kept = days.get(entity.id);
  if (kept && Date.now() - kept.at < 600_000) return kept.points;
  const points = irori
    .history(entity.id)
    .then((past) => past
      .map((record) => [Date.parse(record.last_changed), record.state?.value ?? record.state?.current_temperature])
      .filter(([, number]) => typeof number === "number"))
    .catch(() => []);
  days.set(entity.id, { at: Date.now(), points });
  return points;
}

/** Draws an entity's last day into `holder`: a line over a fading area. Nothing without one. */
async function spark(holder, entity) {
  const points = await dayOf(entity);
  if (points.length < 3) return;
  const [width, height] = [300, 60];
  const until = Date.now();
  const from = until - 86_400_000;
  const numbers = points.map(([, number]) => number);
  const low = Math.min(...numbers);
  // A steady reading is a flat line, not a mountain range of tenths.
  const span = Math.max(1.5, Math.max(...numbers) - low);
  const x = (at) => ((Math.max(from, at) - from) / (until - from)) * width;
  const y = (number) => height - 4 - ((number - low) / span) * (height - 10);
  const line = [...points, [until, numbers.at(-1)]]
    .map(([at, number], i) => `${i ? "L" : "M"}${x(at).toFixed(1)} ${y(number).toFixed(1)}`)
    .join("");
  const label = `Last 24 hours: from ${degrees(low)} to ${degrees(Math.max(...numbers))}`;
  holder.replaceChildren(svg(
    { viewBox: `0 0 ${width} ${height}`, preserveAspectRatio: "none", role: "img", "aria-label": label },
    [`${line}L${width} ${height}L${x(points[0][0]).toFixed(1)} ${height}Z`, "area"],
    [line, "line"],
  ));
}

// ---- The Home tab --------------------------------------------------------------------------------

function thermostat(entity) {
  const { min_temp: min = 5, max_temp: max = 35, target_temperature_step: step = 0.5 } = entity.capabilities;
  const now = h("span", { class: "now" });
  const doing = h("span", { class: "doing" });
  const target = h("output", { class: "target" });
  // The target somebody asked for, until the thermostat says it has it. It can take seconds, and
  // each press adds to the one before.
  let wanted = null;
  let presses = 0;
  const turn = (by) => async () => {
    const from = wanted ?? value(entity)?.target_temperature;
    if (typeof from !== "number") return;
    wanted = Number(Math.min(max, Math.max(min, from + by)).toFixed(2));
    presses += 1;
    const press = presses;
    redraw();
    const taken = await tell(entity, "set_temperature", { temperature: wanted });
    // One that never says so, or rounds it, shows what it has after a while.
    if (taken) await new Promise((done) => setTimeout(done, 10_000));
    if (press !== presses) return;
    wanted = null;
    redraw();
  };
  const less = h("button", { "aria-label": `Lower ${nameOf(entity)}`, onclick: turn(-step) }, "−");
  const more = h("button", { "aria-label": `Raise ${nameOf(entity)}`, onclick: turn(step) }, "+");
  const chart = h("div", { class: "spark" });
  const card = h("article", { class: "card thermostat" },
    h("div", { class: "row" }, h("h2", {}, nameOf(entity)), doing),
    h("div", { class: "row" }, now, h("div", { class: "stepper" }, less, target, more)),
    chart);
  const redraw = () => {
    const state = value(entity);
    if (state?.target_temperature === wanted) wanted = null;
    const off = !state || state.hvac_mode === "off";
    const heating = state?.hvac_action === "heating"
      || (state?.hvac_action == null && state?.hvac_mode === "heat" && state.current_temperature < state.target_temperature);
    now.textContent = degrees(state?.current_temperature);
    target.textContent = off ? "Off" : degrees(wanted ?? state.target_temperature);
    doing.textContent = off ? "Off" : heating ? "Heating" : state.hvac_action === "cooling" ? "Cooling" : "Holding";
    card.classList.toggle("warm", !off && heating);
    less.disabled = more.disabled = off || typeof state.target_temperature !== "number" || !available(entity);
  };
  watch([entity], redraw);
  spark(chart, entity);
  return card;
}

/** What is playing, wherever it is. Gone when nothing is. */
function player(entity) {
  const title = h("strong");
  const detail = h("span", { class: "muted" });
  const button = h("button", { class: "round", onclick: () => tell(entity, "media_play_pause") });
  const card = h("article", { class: "card player" }, icon("media_player"), h("div", { class: "grow" }, title, detail), button);
  watch([entity], () => {
    const state = value(entity);
    const playing = state?.state === "playing";
    card.hidden = !playing && state?.state !== "paused";
    title.textContent = state?.title ?? state?.app ?? nameOf(entity);
    detail.textContent = [nameOf(entity), areaName(entity)].filter(Boolean).join(" · ");
    button.setAttribute("aria-label", `${playing ? "Pause" : "Play"} ${nameOf(entity)}`);
    button.replaceChildren(svg({ viewBox: "0 0 24 24", "aria-hidden": "true", class: "solid" },
      [playing ? "M7 5h3.5v14H7zM13.5 5H17v14h-3.5z" : "M8 5l11 7-11 7z"]));
  });
  return card;
}

function tile(entity) {
  const cover = kind(entity) === "cover";
  const word = h("span", { class: "muted" });
  const press = () => {
    if (!cover) return tell(entity, "toggle");
    return tell(entity, value(entity)?.state === "closed" ? "open" : "close");
  };
  const button = h("button", { class: `tile ${kind(entity)}`, onclick: press },
    icon(kind(entity)), h("span", { class: "words" }, h("span", { class: "name" }, entity.name === "Contact" ? nameOf(entity) : entity.name), word));
  watch([entity], () => {
    const state = value(entity);
    const active = cover ? state != null && state.state !== "closed" : isOn(entity);
    button.disabled = !available(entity);
    button.setAttribute("aria-pressed", String(active));
    const dimmed = active && state.brightness ? `${Math.round((state.brightness / 255) * 100)}%` : "On";
    if (!available(entity)) word.textContent = "Unavailable";
    else if (cover) word.textContent = state ? state.state[0].toUpperCase() + state.state.slice(1) : "";
    else word.textContent = active ? dimmed : "Off";
  });
  return button;
}

const byName = (a, b) => a.name.localeCompare(b.name);

function room(area) {
  const here = home.entities.filter((e) => !e.entity_category && areaOf(e) === area.id);
  const of = (name) => here.filter((e) => kind(e) === "sensor" && cls(e) === name && typeof value(e)?.value === "number");
  // A room sensor before a printer's nozzle: the one whose device also measures humidity.
  const humid = of("humidity");
  const airs = of("temperature").filter((e) => value(e).value > -40 && value(e).value < 50);
  const temperature = airs.find((e) => humid.some((other) => other.device_id === e.device_id))
    ?? airs.find((e) => /^(room )?temperature$/i.test(e.name))
    ?? here.find((e) => kind(e) === "climate");
  const humidity = temperature && humid.find((e) => e.device_id === temperature.device_id);
  const lights = here.filter((e) => kind(e) === "light").sort(byName);
  const others = here.filter((e) => kind(e) === "switch").sort(byName);
  const covers = here.filter((e) => kind(e) === "cover" && !ENTRANCES.includes(cls(e)));
  const tiles = [...lights, ...covers, ...others];
  if (!tiles.length && !temperature) return null;

  const card = h("article", { class: "card room" });
  const reading = h("span", { class: "reading" });
  const off = h("button", { class: "quiet", onclick: () => lights.filter(isOn).forEach((light) => tell(light, "turn_off")) }, "Lights off");
  const chart = h("div", { class: "spark" });
  card.append(h("div", { class: "row" }, h("h2", {}, area.name), off, reading));
  if (temperature) {
    card.append(chart);
    spark(chart, temperature);
  }
  if (tiles.length) card.append(h("div", { class: "tiles" }, ...tiles.map(tile)));
  watch([temperature, humidity, ...lights].filter(Boolean), () => {
    const degreesNow = temperature && (value(temperature)?.value ?? value(temperature)?.current_temperature);
    reading.replaceChildren(...(temperature ? [degrees(degreesNow)] : []),
      ...(humidity ? [h("small", {}, ` ${Math.round(value(humidity)?.value ?? 0)}%`)] : []));
    const lit = lights.some(isOn);
    card.classList.toggle("lit", lit);
    off.hidden = !lit;
  });
  return card;
}

// ---- The Security tab ------------------------------------------------------------------------------

const pictures = new Map();

function camera(entity) {
  const image = h("img", { alt: "" });
  const empty = h("span", { class: "empty" }, "No picture");
  const live = h("span", { class: "live" }, "Recording");
  const button = h("button", { class: "camera", "aria-label": `${nameOf(entity)}: show it larger`, onclick: () => enlarge(entity) },
    image, empty, h("span", { class: "caption" }, h("span", {}, nameOf(entity)), live));
  const draw = () => {
    const picture = pictures.get(entity.id);
    image.hidden = !picture;
    empty.hidden = !!picture;
    button.disabled = !picture;
    if (picture && image.getAttribute("src") !== picture) image.src = picture;
    live.hidden = value(entity)?.state !== "recording";
  };
  watch([entity], draw);
  return button;
}

function enlarge(entity) {
  const image = $("viewer").querySelector("img");
  image.src = pictures.get(entity.id);
  image.alt = nameOf(entity);
  $("viewer").showModal();
}

async function refreshPictures() {
  await Promise.all(all("camera").map(async (entity) => {
    try {
      pictures.set(entity.id, await irori.picture(entity.id));
    } catch {
      // A camera that has no picture now keeps the last one.
    }
    watchers.get(entity.id)?.forEach((redraw) => redraw());
  }));
}

/** A lock or an entrance, with one button. To let somebody in takes a second press. */
function entry(entity) {
  const lock = kind(entity) === "lock";
  const glyph = h("span", { class: "glyph" });
  const word = h("span", { class: "muted" });
  const button = h("button", { class: "act" });
  const line = h("li", {}, glyph, h("div", { class: "grow" }, h("strong", {}, nameOf(entity)), word), button);
  let sure = null;
  const shut = () => value(entity)?.state === (lock ? "locked" : "closed");
  const draw = () => {
    const state = value(entity)?.state ?? "unknown";
    line.classList.toggle("open", !shut());
    glyph.replaceChildren(icon(lock ? (shut() ? "lock" : "unlocked") : "door"));
    const now = available(entity) ? state[0].toUpperCase() + state.slice(1) : "Unavailable";
    word.textContent = [now, areaName(entity)].filter(Boolean).join(" · ");
    const action = shut() ? (lock ? "Unlock" : "Open") : lock ? "Lock" : "Close";
    button.textContent = sure ? "Press again" : action;
    button.setAttribute("aria-label", `${sure ? `Press again to ${action.toLowerCase()}` : action} ${nameOf(entity)}`);
    button.classList.toggle("sure", !!sure);
    button.disabled = !available(entity);
  };
  button.addEventListener("click", () => {
    const letsIn = shut();
    if (letsIn && !sure) {
      sure = setTimeout(() => { sure = null; draw(); }, 4000);
      return draw();
    }
    clearTimeout(sure);
    sure = null;
    draw();
    return tell(entity, letsIn ? (lock ? "unlock" : "open") : lock ? "lock" : "close");
  });
  watch([entity], draw);
  return line;
}

function sensor(entity, glyphName, yes, no) {
  const word = h("span", { class: "muted" });
  const line = h("li", {}, h("span", { class: "glyph" }, icon(glyphName)),
    h("div", { class: "grow" }, h("strong", {}, nameOf(entity)), h("span", { class: "muted" }, areaName(entity))), word);
  watch([entity], () => {
    line.classList.toggle("open", isOn(entity) && glyphName !== "motion");
    line.classList.toggle("moving", isOn(entity) && glyphName === "motion");
    word.textContent = !available(entity) ? "Unavailable" : !value(entity) ? "Unknown" : isOn(entity) ? yes : `${no}${glyphName === "motion" ? ` ${ago(entity)}` : ""}`;
  });
  return line;
}

function group(title, lines) {
  return lines.length ? h("article", { class: "card" }, h("h2", {}, title), h("ul", { class: "list" }, ...lines)) : null;
}

function security() {
  const status = h("div", { class: "status" });
  const cameras = all("camera").sort((a, b) => nameOf(a).localeCompare(nameOf(b)));
  const safety = watched();
  watch(safety, () => {
    const found = alerts();
    status.classList.toggle("alarmed", found.length > 0);
    status.replaceChildren(icon(found.length ? "hazard" : "shield"), h("div", {},
      h("strong", {}, found.length ? (found.length === 1 ? "1 thing to look at" : `${found.length} things to look at`) : "All secure"),
      h("span", { class: "muted" }, found.length ? found.map(({ text }) => text).join(", ") : "Everything is closed and locked.")));
  });
  const lines = [
    group("Locks and entrances", [...all("lock"), ...entrances()].map(entry)),
    group("Doors and windows", binary(OPENINGS).map((e) => sensor(e, "door", "Open", "Closed"))),
    group("Movement", binary(MOVEMENT).map((e) => sensor(e, "motion", "Now", "Last"))),
    group("Smoke and water", binary(HAZARDS).map((e) => sensor(e, "hazard", "Alarm", "Clear"))),
  ].filter(Boolean);
  return [
    ...(safety.length ? [status] : []),
    ...(cameras.length ? [h("div", { class: "cameras" }, ...cameras.map(camera))] : []),
    h("div", { class: "groups" }, ...lines),
  ];
}

// ---- The whole page ----------------------------------------------------------------------------------

function chips() {
  const lights = all("light");
  const lit = h("span", { class: "chip" });
  watch(lights, () => {
    const count = lights.filter(isOn).length;
    lit.textContent = count === 0 ? "All lights off" : count === 1 ? "1 light on" : `${count} lights on`;
  });
  const guard = h("button", { class: "chip", onclick: () => choose("security", true) });
  watch(watched(), () => {
    const count = alerts().length;
    guard.textContent = count ? (count === 1 ? "1 thing to look at" : `${count} things to look at`) : "All secure";
    guard.classList.toggle("warn", count > 0);
    $("badge").hidden = !count;
    $("badge").textContent = count;
  });
  return [...(lights.length ? [lit] : []), guard];
}

function draw() {
  watchers.clear();
  $("chips").replaceChildren(...chips());
  $("climate").replaceChildren(...all("climate").map(thermostat));
  $("playing").replaceChildren(...all("media_player").map(player));
  const areas = [...home.areas].sort(byName);
  $("rooms").replaceChildren(...[...areas, { id: "", name: "Elsewhere" }].map(room).filter(Boolean));
  $("security").replaceChildren(...security());
}

const TABS = ["home", "security"];
function choose(name, focus) {
  for (const tab of TABS) {
    const chosen = tab === name;
    $(`tab-${tab}`).setAttribute("aria-selected", String(chosen));
    $(`tab-${tab}`).tabIndex = chosen ? 0 : -1;
    $(`panel-${tab}`).hidden = !chosen;
  }
  document.body.dataset.tab = name;
  if (focus) $(`tab-${name}`).focus();
  scrollTo(0, 0);
  if (name === "security") refreshPictures();
}
for (const tab of TABS) {
  $(`tab-${tab}`).addEventListener("click", () => choose(tab));
  $(`tab-${tab}`).addEventListener("keydown", (event) => {
    if (["ArrowLeft", "ArrowRight"].includes(event.key)) choose(TABS.find((other) => other !== tab), true);
  });
}

$("viewer").querySelector(".close").addEventListener("click", () => $("viewer").close());
$("viewer").addEventListener("click", (event) => {
  if (event.target === $("viewer")) $("viewer").close();
});

function tick() {
  const now = new Date();
  const hour = now.getHours();
  $("greeting").textContent = hour < 5 ? "Good night" : hour < 12 ? "Good morning" : hour < 18 ? "Good afternoon" : "Good evening";
  $("clock").textContent = now.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  $("date").textContent = now.toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });
}

async function load() {
  home = await irori.home();
  states.clear();
  for (const state of home.states) states.set(state.entity_id, state);
  draw();
  refreshPictures();
}

irori.on("state", ({ entity_id, state }) => {
  states.set(entity_id, state);
  watchers.get(entity_id)?.forEach((redraw) => redraw());
});
irori.on("changed", load);

tick();
choose("home");
setInterval(tick, 10_000);
// Pictures, the lines and "5 min ago" grow old; the states don't.
setInterval(refreshPictures, 60_000);
setInterval(draw, 600_000);
load().catch((error) => show(String(error.message ?? error)));
