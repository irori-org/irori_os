// Records `snapshot.json` from a real Irori, in a scratch home made and thrown away here.
//
//     cargo build -p irori
//     node demo/record.mjs <path to irori>
//
// The home has the rooms and the floorplan in `seed/`, the sample dashboard, the Demo and Automations extensions,
// the Demo's devices, and the pretend devices in `devices/`. Irori gives those their ids and checks them as
// it does any extension's, but none of their extensions runs here: each is replaced by `replay.mjs`,
// so nothing looks for devices on the network. It listens on this machine only, and its owner's
// password is made up for the run.

import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { rmSync } from "node:fs";
import { appendFile, chmod, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";

const here = import.meta.dirname;
const checkout = resolve(here, "..");
const program = process.argv[2];
if (!program) {
  console.error("usage: node demo/record.mjs <path to irori>");
  process.exit(2);
}

const port = process.env.DEMO_PORT ?? "8569";
const base = `http://127.0.0.1:${port}`;
const home = await mkdtemp(join(tmpdir(), "irori-demo-"));
// Also when something goes wrong before Irori runs, or Ctrl-C stops this.
process.once("exit", () => rmSync(home, { recursive: true, force: true }));
for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => process.exit(1));
const FLOWS = join(here, "seed/flows");
await cp(join(here, "seed"), join(home, "config"), { recursive: true, filter: (from) => from !== FLOWS });

/** What a person would have typed into an extension that needs it before it starts. All of it is
    made up, and none of it is used. Secrets are not in the recording, only that there is one. */
const SETTINGS = {
  bambu: 'host = "printer.local"\nserial = "00DEMO0000000001"\n',
  forecast_solar: "tilt = 35\ndirection = 180\npeak_power = 4.2\n",
  homeassistant: 'url = "http://homeassistant.local:8123"\n',
  ical: 'calendars = ["Family", "Waste collection"]\n',
  mqtt: 'host = "broker.local"\n',
  zigbee: 'serial_port = "/dev/ttyUSB0"\n',
};
const SECRETS = `[bambu]
access_code = "made up"

[cloudflared]
token = "made up"

[homeassistant]
token = "made up"

[ical.links]
Family = "https://calendar.example/family.ics"
"Waste collection" = "https://calendar.example/waste.ics"
`;

/** The room a person would have put each device in. Null for what is in no room. */
const ROOMS = {
  "AirGradient 4e5f": "living_room",
  "Aquarium thermometer": "living_room",
  "Bambu Lab printer 0001": "basement",
  "Basement heating": "basement",
  "Basement motion sensor": "basement",
  "Calendars": null,
  "Cat feeder": "kitchen",
  "Cloudflare Tunnel": null,
  "Desk node": "living_room",
  "Dining room display": "dining_room",
  "Distribution board DEMO-DB": "garage",
  "Driveway camera": "approach",
  "Electric water heater DEMO-WH": "basement",
  "Garden gate": "garden",
  "Heated blanket": "living_room",
  "Kitchen speaker": "kitchen",
  "Litter box": "basement",
  "Living room curtain": "living_room",
  "Living room presence": "living_room",
  "Mail slot contact": "approach",
  "Pantry meter": "kitchen",
  "Patio awning": "garden",
  "Pendant light": "dining_room",
  "Porch light": "approach",
  "Power strip": "living_room",
  "Printer socket": "living_room",
  "Reading lamp": "living_room",
  "Robot vacuum": "living_room",
  "Router": "living_room",
  "Solar forecast": null,
  "Solar power DEMO-PV": "garden",
  "SwitchBot hub": "living_room",
  "Washing machine plug": "basement",
  "Weather forecast": null,
  "Weather station": "garden",
};

/** What the machine that runs the demo home says of itself, in percent. */
const HUB = { "sensor.irori_cpu": 7, "sensor.irori_disk": 31, "sensor.irori_memory": 38 };

/** The home's list, made with the helper builder as a person would. */
const LIST = { name: "Shopping list", items: ["Milk", "Coffee", "Dishwasher tablets", "Cat food"], bought: "Coffee" };

/** Puts in a package for each file of `devices/`: the extension's own manifest and settings
    form, with `replay.mjs` in place of its program. Returns their ids. */
async function standIns() {
  const files = (await readdir(join(here, "devices"))).filter((file) => file.endsWith(".json"));
  for (const file of files) {
    const id = basename(file, ".json");
    const source = join(checkout, "extensions/protocols", id);
    const dest = join(home, "data/extensions", id);
    await mkdir(join(dest, "bin"), { recursive: true });
    const manifest = await readFile(join(source, "irori-extension.toml"), "utf8");
    const named = [...manifest.matchAll(/^(?:icon|config_schema) = "(.+)"$/gm)].map((m) => m[1]);
    for (const part of ["irori-extension.toml", ...named]) {
      await cp(join(source, part), join(dest, part));
    }
    const program = join(dest, /^run = \{ command = "(.+?)"/m.exec(manifest)[1]);
    const run = [process.execPath, join(here, "replay.mjs"), join(here, "devices", file)];
    await writeFile(program, `#!/bin/sh\nexec ${run.map((part) => `'${part}'`).join(" ")}\n`);
    await chmod(program, 0o755);
    // What an install from the catalog leaves, so Irori lists it as official (`packages.rs`).
    await writeFile(join(dest, ".irori-official"), id);
  }
  await mkdir(join(home, "config/extensions"), { recursive: true });
  for (const [id, settings] of Object.entries(SETTINGS)) {
    await writeFile(join(home, `config/extensions/${id}.toml`), settings);
  }
  await appendFile(join(home, "config/secrets.toml"), SECRETS, { mode: 0o600 });
  return files.map((file) => basename(file, ".json"));
}
const others = await standIns();

/** The dashboard of the home: the sample one, as `xtask/src/demo.rs` puts it in the build. */
const DASHBOARD = "at_a_glance";
await cp(join(checkout, "examples/dashboards", DASHBOARD), join(home, "config/dashboards", DASHBOARD), {
  recursive: true,
});

/** What the page asks about dashboards, by address. */
async function dashboards() {
  const list = await ask("GET", "/api/dashboards");
  const one = `/api/dashboards/${DASHBOARD}`;
  return {
    // Irori serves each from an address it makes up when it starts. In the build it has its id.
    "/api/dashboards": list.map((entry) => ({ ...entry, src: `/boards/${entry.id}/` })),
    [one]: await ask("GET", one),
    [`${one}/versions`]: await ask("GET", `${one}/versions`),
  };
}

/** The home's automations: those in `seed/flows`, as Irori reads them. Each has to be ready to run.
    They go in last, so they change nothing in the rest of the recording. */
async function flows() {
  await cp(FLOWS, join(home, "config/flows"), { recursive: true });
  const wanted = (await readdir(FLOWS)).length;
  const asked = async (method, params) =>
    (await ask("POST", "/api/apps/automations/rpc", { method, params })).value;
  const listed = await until("the flows", async () => {
    const { flows: found, file_problems: unread } = await asked("flows.list", {});
    if (unread.length) console.error(JSON.stringify(unread));
    return found.length === wanted && found;
  });
  const all = {};
  for (const { id } of listed) {
    const { flow, problems, armed } = await asked("flows.get", { id });
    if (problems.length) throw new Error(`${id}: ${JSON.stringify([armed, problems])}`);
    all[id] = flow;
  }
  return all;
}

const server = spawn(
  resolve(program),
  ["run", "--bind", `127.0.0.1:${port}`, "--data", join(home, "data"), "--config", join(home, "config")],
  // Install builds the two extensions from this checkout.
  { cwd: checkout, stdio: ["ignore", "ignore", "inherit"] },
);
let stopped = false;
const ended = new Promise((done) => server.once("exit", done));
server.once("exit", () => (stopped = true));
process.once("exit", () => server.kill());

const headers = { "x-irori-ui": "1", "content-type": "application/json" };

async function ask(method, path, body) {
  const response = await fetch(base + path, { method, headers, body: body && JSON.stringify(body) });
  const cookie = response.headers.getSetCookie().map((cookie) => cookie.split(";")[0]);
  if (cookie.length) headers.cookie = cookie.join("; ");
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
  return text && JSON.parse(text);
}

/** What each of the Demo's cameras sees, by address: a small drawing, with the time of the Demo's
    day on it. Null unless that is around noon, so the pictures are light. */
async function pictures() {
  const { entities } = await ask("GET", "/api/home");
  const cameras = entities.filter(({ id, protocol }) => protocol === "demo" && id.startsWith("camera."));
  const seen = {};
  for (const { id } of cameras) {
    const path = `/api/entities/${id}/picture`;
    const response = await fetch(base + path, { headers });
    if (response.headers.get("content-type") !== "image/svg+xml") throw new Error(`${path}: no drawing`);
    seen[path] = await response.text();
    if (!/· 1[0-4]:\d\d</.test(seen[path])) return null;
  }
  return seen;
}

async function until(what, ready) {
  for (let tries = 0; tries < 240; tries += 1) {
    if (stopped) throw new Error("irori stopped");
    const found = await ready().catch(() => null);
    if (found) return found;
    await new Promise((done) => setTimeout(done, 500));
  }
  throw new Error(`waited too long for ${what}`);
}

try {
  headers["x-irori-setup-code"] = await until("the setup code", async () =>
    (await readFile(join(home, "data/setup.code"), "utf8")).trim(),
  );
  await until("the server", () => ask("GET", "/api/health"));
  await ask("POST", "/api/setup", { name: "Demo", password: randomUUID() });
  delete headers["x-irori-setup-code"];
  await ask("POST", "/api/extensions/demo/install", {});
  await until("the demo devices", async () => {
    const { held = [], devices, floorplan } = await ask("GET", "/api/home");
    if (held.some((device) => device.protocol === "demo")) {
      await ask("POST", "/api/devices/add", { protocol: "demo" });
      return false;
    }
    // It says its devices one after the other, so none left to add isn't all of them.
    const there = new Set(devices.map((device) => device.id));
    const placed = Object.values(floorplan.floors).flatMap((level) => level.devices);
    return placed.every(({ device }) => there.has(device) || !device.startsWith("demo_"));
  });
  for (const id of others) {
    const { devices } = JSON.parse(await readFile(join(here, `devices/${id}.json`), "utf8"));
    await until(`the devices of ${id}`, async () => {
      const { held = [] } = await ask("GET", "/api/home");
      return held.filter((device) => device.protocol === id).length === devices.length;
    });
    await ask("POST", "/api/devices/add", { protocol: id });
  }
  for (const device of await ask("GET", "/api/devices")) {
    const area = ROOMS[device.name];
    if (area) await ask("PATCH", `/api/devices/${device.id}`, { area });
    else if (area === undefined && others.includes(device.protocol)) throw new Error(`${device.name} has no room`);
  }
  await ask("POST", "/api/extensions/automations/install", {});
  await until("the automations", async () => (await ask("GET", "/api/apps")).some(({ built }) => built));
  const { entity_id: list } = await ask("POST", "/api/helpers/lists", { name: LIST.name });
  const tell = (command, data) => ask("POST", "/api/command", { entity_id: list, command, data });
  // A helper takes commands once it has a value, a moment after it is made. A command before that
  // would be a failed one in the activity log.
  await until("the list", async () =>
    (await ask("GET", "/api/home")).states.some(({ entity_id, state }) => entity_id === list && state));
  for (const item of LIST.items) await tell("add_item", { item });
  await tell("update_item", { item: LIST.bought, status: "completed" });
  // Not every entity has a value: a camera or a button has none to report.
  await until("the lights", async () => {
    const { states } = await ask("GET", "/api/home");
    const lights = states.filter((state) => state.entity_id.startsWith("light."));
    return lights.length && lights.every((state) => state.state);
  });
  // Irori's own word on whether each is up to date, which comes a moment later.
  await until("the extensions' versions", async () => {
    const { states } = await ask("GET", "/api/home");
    return ["demo", "automations", ...others].every((id) => states.some((state) => state.entity_id === `update.irori_${id}`));
  });

  // Lights that are on, so the plan has something to show.
  for (const id of ["light.living_room_lamp", "light.kitchen_ceiling_light"]) {
    await ask("POST", "/api/command", { entity_id: id, command: "turn_on" });
  }
  // Waited for first: what follows holds for less than a minute.
  const drawn = await until("daylight", pictures);
  // The Demo home lives its own day: its door opens, its lock unlocks, its TV stops. A visitor
  // should find it the same whenever it was recorded.
  for (const [entity_id, command, settled] of [
    ["cover.garage_door", "close", "closed"],
    ["lock.foyer_door_lock", "lock", "locked"],
    ["media_player.tv", "media_play", "playing"],
  ]) {
    await ask("POST", "/api/command", { entity_id, command });
    await until(entity_id, async () => {
      const { states } = await ask("GET", "/api/home");
      return states.find((state) => state.entity_id === entity_id).state.state === settled;
    });
  }
  const snapshot = {
    recorded_at: new Date().toISOString(),
    session: await ask("GET", "/api/session"),
    // The boot id and the uptime belong to the run, not to the home.
    health: { ...(await ask("GET", "/api/health")), boot_id: "demo", uptime_ms: 0 },
    apps: await ask("GET", "/api/apps"),
    place: await ask("GET", "/api/place"),
    recorder: await ask("GET", "/api/recorder"),
    users: await ask("GET", "/api/users"),
    activity: (await ask("GET", "/api/audit?limit=1000")).entries,
    catalog: await ask("GET", "/api/catalog"),
    dashboards: await dashboards(),
    pictures: drawn,
    network: await ask("GET", "/api/network"),
    helpers: await ask("GET", "/api/helpers"),
    home: await ask("GET", "/api/home"),
  };
  snapshot.flows = await flows();
  // How busy and how full the machine it is recorded on was stays out of it.
  for (const { entity_id, state } of snapshot.home.states) {
    if (entity_id in HUB) state.value = HUB[entity_id];
  }
  await writeFile(join(here, "snapshot.json"), `${JSON.stringify(snapshot, null, 1)}\n`);
  console.log(`recorded ${snapshot.home.devices.length} devices, ${snapshot.home.entities.length} entities`);
} finally {
  server.kill();
  await ended;
  await rm(home, { recursive: true, force: true });
}
