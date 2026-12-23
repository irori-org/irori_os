// Every room at a glance: the temperature, what is open, a camera still, and a switch for
// each light. It reads only what dashboard.toml lets it.
import { irori } from "/irori/v1/irori.js";

const $ = (id) => document.getElementById(id);
const states = new Map();
let home = { entities: [], devices: [], areas: [], states: [] };

function tick() {
  const now = new Date();
  $("clock").textContent = now.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  $("date").textContent = now.toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });
}

const kind = (id) => id.split(".")[0];
const on = (id) => states.get(id)?.state?.on === true;
const available = (id) => states.get(id)?.availability === "available";

function areaOf(entity) {
  if (entity.area_id) return entity.area_id;
  return home.devices.find((device) => device.id === entity.device_id)?.area_id ?? "";
}

function rooms() {
  const byArea = new Map();
  for (const entity of home.entities) {
    if (entity.entity_category) continue;
    const area = areaOf(entity);
    if (!byArea.has(area)) byArea.set(area, []);
    byArea.get(area).push(entity);
  }
  const named = home.areas.map((area) => ({ id: area.id, name: area.name }));
  named.push({ id: "", name: "Elsewhere" });
  return named
    .map((area) => ({ ...area, entities: byArea.get(area.id) ?? [] }))
    .filter((area) => area.entities.length > 0);
}

function temperature(entities) {
  for (const entity of entities) {
    const state = states.get(entity.id)?.state;
    if (kind(entity.id) === "climate" && typeof state?.current_temperature === "number") return state.current_temperature;
    if (kind(entity.id) === "sensor" && entity.capabilities?.device_class === "temperature"
        && typeof state?.value === "number") return state.value;
  }
  return null;
}

function alerts(entities) {
  const out = [];
  for (const entity of entities) {
    const state = states.get(entity.id)?.state;
    const kindOf = kind(entity.id);
    const cls = entity.capabilities?.device_class;
    if (kindOf === "binary_sensor" && state?.on && ["door", "window", "opening", "garage_door"].includes(cls)) out.push(`${entity.name} open`);
    if (kindOf === "binary_sensor" && state?.on && ["moisture", "smoke", "gas"].includes(cls)) out.push(entity.name);
    if (kindOf === "lock" && state?.state === "unlocked") out.push(`${entity.name} unlocked`);
  }
  return out;
}

async function flip(id, button) {
  button.disabled = true;
  try {
    await irori.command(id, "toggle");
  } catch (error) {
    show(String(error.message ?? error));
  } finally {
    button.disabled = !available(id);
  }
}

function show(text) {
  $("trouble").hidden = !text;
  $("trouble").textContent = text ?? "";
}

const pictures = new Map();

function draw() {
  const main = $("rooms");
  main.replaceChildren();
  let lit = 0;
  let open = 0;
  for (const room of rooms()) {
    const card = document.createElement("section");
    card.className = "room";
    const title = document.createElement("h2");
    title.textContent = room.name;
    card.append(title);

    const facts = document.createElement("div");
    facts.className = "facts";
    const temp = temperature(room.entities);
    if (temp !== null) {
      const span = document.createElement("span");
      span.className = "temp";
      span.textContent = `${temp.toFixed(1)}°`;
      facts.append(span);
    }
    for (const alert of alerts(room.entities)) {
      const span = document.createElement("span");
      span.className = "alert";
      span.textContent = alert;
      facts.append(span);
      open++;
    }
    card.append(facts);

    const camera = room.entities.find((entity) => kind(entity.id) === "camera");
    if (camera) {
      const img = document.createElement("img");
      img.alt = camera.name;
      if (pictures.has(camera.id)) img.src = pictures.get(camera.id);
      card.append(img);
    }

    const switches = document.createElement("div");
    switches.className = "switches";
    for (const entity of room.entities.filter((e) => ["light", "switch"].includes(kind(e.id)))) {
      const button = document.createElement("button");
      button.className = "switch";
      button.setAttribute("aria-pressed", String(on(entity.id)));
      button.disabled = !available(entity.id);
      button.innerHTML = '<span class="dot"></span>';
      button.append(entity.name);
      button.addEventListener("click", () => flip(entity.id, button));
      switches.append(button);
      if (kind(entity.id) === "light" && on(entity.id)) {
        card.classList.add("lit");
        lit++;
      }
    }
    if (switches.children.length) card.append(switches);
    // A room with nothing to show or switch is left out.
    if (card.children.length > 2 || facts.children.length) main.append(card);
  }
  const summary = $("summary");
  summary.replaceChildren();
  const pill = (text, warn) => {
    const span = document.createElement("span");
    span.className = warn ? "pill warn" : "pill";
    span.textContent = text;
    summary.append(span);
  };
  pill(lit === 1 ? "1 light on" : `${lit} lights on`);
  if (open) pill(open === 1 ? "1 thing needs a look" : `${open} things need a look`, true);
}

async function refreshPictures() {
  for (const camera of home.entities.filter((entity) => kind(entity.id) === "camera")) {
    try {
      pictures.set(camera.id, await irori.picture(camera.id));
    } catch {
      // A camera that has no picture now just shows none.
    }
  }
  draw();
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
  draw();
});
irori.on("changed", load);

tick();
setInterval(tick, 10_000);
setInterval(refreshPictures, 60_000);
load().catch((error) => show(String(error.message ?? error)));
