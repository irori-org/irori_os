// Checks the faked server without a browser. It needs `demo/dist`, for Irori's rules:
//
//     cargo xtask demo && node --test demo/fake.test.mjs

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { resolveObjectURL } from "node:buffer";
import vm from "node:vm";

import relay from "./assistant/worker.mjs";
import { pretendCloudflare, pretendModel } from "./assistant/stand_in.mjs";

const read = (file) => readFile(join(import.meta.dirname, file), "utf8");
const LAMP = "light.living_room_lamp";

const RELAY = "https://relay.example/";

/** A page with the fake in it. `passed` is what reached the real network. With `cloudflare`, the
    demo was built with an assistant. `failing` is what goes wrong first when it reads the home.
    `opened` is when the page is opened. */
async function page(path = "/floorplan", cloudflare = null, failing = [], opened = Date.now()) {
  const passed = [];
  class RealWebSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;
    constructor(url) {
      passed.push(url);
    }
  }
  const snapshot = await read("snapshot.json");
  const replaced = [];
  const window = {
    WebSocket: RealWebSocket,
    addEventListener() {},
    fetch: async (input, init) => {
      passed.push(input);
      if (input === RELAY) {
        const headers = { ...init.headers, origin: "https://try.example", "cf-connecting-ip": "192.0.2.1" };
        return relay.fetch(new Request(input, { ...init, headers }), cloudflare);
      }
      const files = { "/demo/rules.wasm": "dist/demo/rules.wasm", "/demo/guide.md": "../crates/irori/dashboards/guide.md", "/demo/automations.wasm": "dist/demo/automations.wasm" };
      if (files[input]) return new Response(await readFile(join(import.meta.dirname, files[input])));
      if (failing.length) throw failing.shift();
      return new Response(snapshot);
    },
  };
  // Time passes only when a test says so.
  let now = opened;
  const timers = [];
  const pass = (ms) => {
    const until = now + ms;
    for (;;) {
      timers.sort((a, b) => a.at - b.at);
      if (!timers.length || timers[0].at > until) break;
      const timer = timers.shift();
      now = timer.at;
      timer.run();
    }
    now = until;
  };
  const context = {
    window,
    Date: class extends Date {
      constructor(...args) {
        super(...(args.length ? args : [now]));
      }
      static now() {
        return now;
      }
    },
    setTimeout: (run, ms = 0) => {
      const timer = { run, at: now + ms };
      timers.push(timer);
      return timer;
    },
    clearTimeout: (timer) => {
      if (timers.includes(timer)) timers.splice(timers.indexOf(timer), 1);
    },
    location: { href: `https://try.example${path}`, origin: "https://try.example", host: "try.example", pathname: path },
    history: { replaceState: (...args) => replaced.push(args[2]) },
    document: { addEventListener() {} },
    // Node has no relative addresses for a Request to be relative to.
    Request: class extends Request {
      constructor(input, init) {
        super(typeof input === "string" ? new URL(input, "https://try.example") : input, init);
      }
    },
    CloseEvent: class extends Event {
      constructor(type, { code, wasClean }) {
        super(type);
        Object.assign(this, { code, wasClean });
      }
    },
    URL, Response, Event, EventTarget, MessageEvent, crypto,
    AbortController, Blob, ReadableStream, structuredClone, TextDecoder, TextEncoder, WebAssembly, console,
  };
  const scripts = await Promise.all(["history.js", "boards.js", "helpers.js", "home_assistant.js", "engine.js", "chat.js", "fake.js"].map(read));
  const address = `const demoRelay = ${JSON.stringify(cloudflare && RELAY)};\n`;
  vm.runInNewContext(address + scripts.join(""), context);
  const command = (body) =>
    window.fetch("/api/command", { method: "POST", body: JSON.stringify(body) });
  /** Sends a command and returns the entity's value after it. */
  const tell = async (entity_id, name, data) => {
    const response = await command({ entity_id, command: name, data });
    assert.equal(response.status, 200, `${entity_id} ${name}`);
    return (await response.json()).state;
  };
  const valueOf = async (id) => {
    const home = await (await window.fetch("/api/home")).json();
    return home.states.find((state) => state.entity_id === id).state;
  };
  return { window, passed, replaced, command, tell, valueOf, pass };
}

/** The messages of a live socket, one `await next()` at a time. */
function follow(window, path = "/api/ws") {
  const socket = new window.WebSocket(`wss://try.example${path}`);
  const heard = [];
  const waiting = [];
  const hear = (what) => (waiting.length ? waiting.shift()(what) : heard.push(what));
  socket.onmessage = (event) => hear(JSON.parse(event.data));
  socket.addEventListener("close", (event) => hear({ closed: event.code }));
  const next = () =>
    heard.length ? Promise.resolve(heard.shift()) : new Promise((done) => waiting.push(done));
  return { socket, next };
}

/** What the Automations page asks its extension. */
async function app(window, method, params = {}) {
  const response = await window.fetch("/api/apps/automations/rpc", {
    method: "POST",
    body: JSON.stringify({ method, params }),
  });
  const body = await response.json();
  assert.equal(response.status, 200, `${method}: ${body.error}`);
  return body.value;
}
const flowsOf = async (window) => (await app(window, "flows.list")).flows;

test("every sample automation is ready to run", async () => {
  const { window } = await page();
  const flows = await flowsOf(window);
  assert.equal(flows.length, 6);
  for (const { id, state, problems } of flows) assert.deepEqual([state, problems], ["armed", 0], id);
});

test("an automation runs when a visitor does what it waits for", async () => {
  const { window, tell, valueOf, pass } = await page();
  await flowsOf(window);
  await tell("media_player.tv", "media_pause");
  pass(6_000);
  assert.equal((await valueOf(LAMP)).brightness, Math.round(0.7 * 255));
  await tell("media_player.tv", "media_play");
  assert.equal((await valueOf(LAMP)).brightness, 51);
  const [last] = await app(window, "runs.list", { id: "tv_time" });
  assert.deepEqual([last.outcome, last.trigger], ["completed", "playing"]);
  // What it did says so, and what made it.
  const home = await (await window.fetch("/api/home")).json();
  const { origin, parent_id: parent } = home.states.find(({ entity_id }) => entity_id === LAMP).context;
  assert.deepEqual(origin, { type: "automation", extension: "automations", run_id: last.run_id });
  assert.ok(parent);
  const lamp = home.entities.find(({ id }) => id === LAMP).device_id;
  const { changes } = await (await window.fetch(`/api/devices/${lamp}/activity`)).json();
  assert.deepEqual(changes[0].by, { kind: "flow", name: "Dim the lights for TV", extension: { id: "automations", name: "Automations" } }, "its device's activity names the flow");
});

test("an automation waits as long as it says", async () => {
  const { window, tell, valueOf, pass } = await page();
  await flowsOf(window);
  await tell("cover.garage_door", "open");
  pass(9 * 60_000);
  assert.equal((await valueOf("cover.garage_door")).state, "open");
  pass(3 * 60_000);
  assert.equal((await valueOf("cover.garage_door")).state, "closed");
});

test("an automation is made, changed, tried, turned off and deleted, and the log says so", async () => {
  const { window } = await page();
  await app(window, "flows.save", { flow: { ...SUNSET, id: "lamp_at_sunset" } });
  assert.equal((await flowsOf(window)).length, 7);
  await app(window, "test", { id: "lamp_at_sunset", trigger: "sunset", dry: true });
  await app(window, "flows.enable", { id: "lamp_at_sunset", enabled: false });
  assert.equal((await flowsOf(window)).find(({ id }) => id === "lamp_at_sunset").state, "disabled");
  await app(window, "flows.delete", { id: "lamp_at_sunset" });
  assert.equal((await flowsOf(window)).length, 6);
  const { entries: rows } = (await api(window, "GET", "/api/audit")).body;
  assert.deepEqual(rows.slice(0, 3).map(({ action, target }) => [action, target]), [
    ["flow_deleted", "lamp_at_sunset"], ["flow_turned_off", "lamp_at_sunset"], ["flow_saved", "lamp_at_sunset"]]);
});

test("an automation that triggers itself does not stop the page", { timeout: 60_000 }, async () => {
  const { window, tell, pass } = await page();
  await flowsOf(window);
  const when = (to) => ({ type: "trigger", trigger: { type: "state", entity: LAMP, to } });
  const call = (service) => ({ type: "call", service, entity: LAMP });
  await app(window, "flows.save", { flow: {
    id: "around", name: "Around", mode: "restart",
    nodes: { is_on: when(true), is_off: when(false), off: call("light.turn_off"), on: call("light.turn_on") },
    wires: [["is_on", "off"], ["is_off", "on"]],
  } });
  await tell(LAMP, "toggle");
  // It goes on with each tick, and the page can still turn it off.
  pass(1_000);
  await app(window, "flows.enable", { id: "around", enabled: false });
  assert.equal((await flowsOf(window)).find(({ id }) => id === "around").state, "disabled");
});

test("an automation with an entity that is gone can still be looked back over", async () => {
  const { window } = await page();
  const flow = structuredClone(SUNSET);
  flow.nodes.sunset.trigger = { type: "state", entity: "light.nowhere", to: true };
  const { would } = await app(window, "backtest", { id: flow.id, flow });
  assert.deepEqual(would, []);
});

test("an automation is brought over from Home Assistant, and switched off there", async () => {
  const { window } = await page();
  const there = async () => (await app(window, "home_assistant.automations")).automations.find(({ name }) => name === "Dinner light");
  assert.equal((await there()).on, true);
  const { flow: id } = await app(window, "home_assistant.bring_over", { entity_id: "automation.dinner_light" });
  const { problems } = await app(window, "flows.get", { id });
  assert.deepEqual(problems, []);
  await app(window, "flows.enable", { id, enabled: true, hand_over: true });
  assert.equal((await there())?.on ?? false, false);
});

test("the page starts signed in, with a home recorded just now", async () => {
  const { window } = await page();
  const session = await (await window.fetch("/api/session")).json();
  assert.equal(session.owner, true);
  assert.equal(session.setup.owner, true);
  const home = await (await window.fetch("/api/home")).json();
  const newest = Math.max(...home.states.map((state) => Date.parse(state.last_reported)));
  assert.ok(Math.abs(Date.now() - newest) < 60_000);
});

test("a home that couldn't be loaded is loaded when it is asked for again", async () => {
  const { window } = await page("/floorplan", null, [new TypeError("Failed to fetch")]);
  assert.deepEqual(await follow(window).next(), { closed: 1006 });
  assert.equal((await follow(window).next()).type, "snapshot");
  assert.equal((await window.fetch("/api/home")).status, 200);
});

test("a light switched off is answered, and said on the live socket", async () => {
  const { window, command } = await page();
  const { next } = follow(window);
  const first = await next();
  assert.equal(first.type, "snapshot");
  const before = first.home.states.find((state) => state.entity_id === LAMP);
  assert.equal(before.state.on, true);

  const answered = await (await command({ entity_id: LAMP, command: "turn_off" })).json();
  assert.equal(answered.state.on, false);
  assert.ok(answered.last_updated > before.last_updated);
  assert.match(answered.context.id, /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/);
  assert.deepEqual(await next(), { type: "state", entity_id: LAMP, state: answered });

  const home = await (await window.fetch("/api/home")).json();
  assert.deepEqual(home.states.find((state) => state.entity_id === LAMP), answered);
});

test("a color puts the white away, and a relay takes no brightness", async () => {
  const { command } = await page();
  const lamp = await (
    await command({ entity_id: LAMP, command: "turn_on", data: { rgb: [255, 0, 0] } })
  ).json();
  assert.equal(lamp.state.color_mode, "rgb");
  assert.equal(lamp.state.color_temp_kelvin, undefined);
  const relay = await (
    await command({
      entity_id: "light.garage_ceiling_light",
      command: "turn_on",
      data: { brightness: 64 },
    })
  ).json();
  assert.equal(relay.state.on, true);
  assert.equal(relay.state.brightness, undefined);
});

test("a switch switches", async () => {
  const { tell } = await page();
  assert.equal((await tell("switch.fridge_plug", "turn_off")).on, false);
});

test("the lock locks itself again, when its setting says to", async () => {
  const { window, tell, valueOf, pass } = await page();
  const id = "lock.foyer_door_lock";
  const setting = "number.foyer_door_lock_lock_again_after";
  const { next } = follow(window);
  await next();
  assert.equal((await tell(id, "unlock")).state, "unlocked");
  await next();
  pass(29_000);
  assert.equal((await valueOf(id)).state, "unlocked");
  pass(1_000);
  const relocked = await next();
  assert.equal(relocked.state.state.state, "locked");
  assert.deepEqual(relocked.state.context.origin, { type: "device", protocol: "demo" });

  await tell(id, "unlock");
  await tell(setting, "set_value", { value: 0 });
  pass(3_600_000);
  assert.equal((await valueOf(id)).state, "unlocked");
  await tell(setting, "set_value", { value: 10 });
  pass(0);
  assert.equal((await valueOf(id)).state, "locked");
  await tell(id, "unlock");
  assert.equal((await tell(id, "lock")).state, "locked");
});

test("the garage door takes its time, stops and turns round", async () => {
  const { tell, valueOf, pass } = await page();
  const id = "cover.garage_door";
  const at = async () => {
    const { state, position } = await valueOf(id);
    return [state, position];
  };
  await tell(id, "open");
  assert.deepEqual(await at(), ["opening", 0]);
  pass(2_000);
  assert.deepEqual(await at(), ["opening", 50]);
  await tell(id, "stop");
  pass(10_000);
  assert.deepEqual(await at(), ["open", 50]);
  await tell(id, "set_position", { position: 70 });
  pass(2_000);
  assert.deepEqual(await at(), ["open", 70]);
  await tell(id, "open");
  await tell(id, "close");
  assert.deepEqual(await at(), ["closing", 70]);
  pass(4_000);
  assert.deepEqual(await at(), ["closed", 0]);
});

test("the TV plays, pauses, skips, and turns off", async () => {
  const { tell } = await page();
  const id = "media_player.tv";
  assert.equal((await tell(id, "media_play_pause")).state, "paused");
  assert.equal((await tell(id, "media_play_pause")).title, "The evening news");
  assert.equal((await tell(id, "media_next_track")).title, "The next show");
  assert.equal((await tell(id, "volume_set", { volume: 15 })).volume, 15);
  assert.equal((await tell(id, "volume_mute", { mute: true })).muted, true);
  const off = await tell(id, "turn_off");
  assert.deepEqual([off.state, off.title, off.volume], ["off", undefined, 15]);
  assert.equal((await tell(id, "turn_on")).state, "idle");
});

test("the thermostat heats a cold room, and refuses a target it can't have", async () => {
  const { command, tell } = await page();
  const id = "climate.thermostat";
  const eco = await tell(id, "set_preset_mode", { preset_mode: "eco" });
  assert.deepEqual([eco.target_temperature, eco.hvac_action], [18.5, "idle"]);
  const warm = await tell(id, "set_temperature", { temperature: 25 });
  assert.deepEqual([warm.preset_mode, warm.hvac_action], [undefined, "heating"]);
  await tell(id, "set_hvac_mode", { hvac_mode: "auto" });
  assert.equal((await tell(id, "turn_off")).hvac_action, "off");
  assert.equal((await tell(id, "turn_on")).hvac_mode, "auto");
  const refused = await command({
    entity_id: id, command: "set_temperature", data: { temperature: 50 },
  });
  assert.equal(refused.status, 400);
  assert.match((await refused.json()).error, /from 7 to 30/);
});

test("the lock at the gate opens, and says who changed it", async () => {
  const { window, tell } = await page();
  const gate = "lock.matter_0000000000000001_0000000000000002";
  assert.equal((await tell(gate, "open")).state, "open");
  assert.equal((await tell(gate, "unlock")).state, "unlocked");
  // Only the Demo extension's lock locks itself again.
  assert.equal((await tell(gate, "lock")).state, "locked");
  const { next } = follow(window);
  await next();
  await tell("switch.relay", "turn_off");
  await next();
  const { entity_id, state } = await next();
  assert.deepEqual([entity_id, state.state.value], ["sensor.power", 0]);
  assert.deepEqual(state.context.origin, { type: "device", protocol: "mqtt" });
});

test("an outlet that is off measures nothing, until it is on again", async () => {
  const { tell, valueOf } = await page();
  const plug = "tplink_02_00_00_00_00_01";
  const power = async () => (await valueOf(`sensor.${plug}_power`)).value;
  assert.equal(await power(), 80.5);
  await tell(`switch.${plug}`, "turn_off");
  await tell(`switch.${plug}`, "turn_off");
  assert.equal(await power(), 0);
  assert.equal((await valueOf(`sensor.${plug}_voltage`)).value, 241.2);
  await tell(`switch.${plug}`, "turn_on");
  assert.equal(await power(), 80.5);
  // Its light is a switch too, and powers nothing.
  await tell(`switch.${plug}_led`, "turn_off");
  assert.equal(await power(), 80.5);
});

test("a thermostat that never said what it was doing doesn't now", async () => {
  const { tell } = await page();
  const id = "climate.matter_0000000000000001_0000000000000004";
  const cool = await tell(id, "set_hvac_mode", { hvac_mode: "cool" });
  assert.deepEqual([cool.hvac_mode, cool.target_temperature], ["cool", 25]);
  assert.equal("hvac_action" in cool, false);
});

test("the vacuum cleans, and goes back to its dock", async () => {
  const { tell, valueOf, pass } = await page();
  const id = "vacuum.switchbot_aabbccddee04";
  assert.equal((await tell(id, "start")).activity, "cleaning");
  assert.equal((await tell(id, "return_to_base")).activity, "returning");
  pass(8_000);
  assert.equal((await valueOf(id)).activity, "docked");
  await tell(id, "return_to_base");
  assert.equal((await valueOf(id)).activity, "docked");
});

test("the water boiler heats up to its target, and not while it is off", async () => {
  const { command, tell, valueOf, pass } = await page();
  const id = "water_heater.water_boiler";
  const { current_temperature: before } = await valueOf(id);
  await tell(id, "turn_off");
  pass(60_000);
  assert.equal((await valueOf(id)).current_temperature, before);
  await tell(id, "turn_on");
  assert.equal((await tell(id, "set_temperature", { temperature: 60 })).operation_mode, "electric");
  pass(5_000);
  assert.equal((await valueOf(id)).current_temperature, before + 1);
  pass(60_000);
  assert.equal((await valueOf(id)).current_temperature, 60);
  const hot = { entity_id: id, command: "set_temperature", data: { temperature: 90 } };
  assert.equal((await command(hot)).status, 400);
});

test("buttons do what they say", async () => {
  const { tell, valueOf, pass } = await page();
  const fed = async () => (await valueOf("sensor.petkit_10001_fed_today")).value;
  const before = await fed();
  await tell("number.petkit_10001_feed_amount", "set_value", { value: 15 });
  await tell("button.petkit_10001_serve", "press");
  assert.equal(await fed(), before + 15);

  const litter = async () => (await valueOf("sensor.petkit_20001_status")).value;
  const press = (what) => tell(`button.petkit_20001_${what}`, "press");
  await press("resume");
  assert.equal(await litter(), "idle");
  await press("clean");
  await press("pause");
  pass(60_000);
  assert.equal(await litter(), "paused");
  await press("resume");
  assert.equal(await litter(), "cleaning");
  pass(8_000);
  assert.equal(await litter(), "idle");

  await tell("button.smoke_detector_test", "press");
  assert.equal((await valueOf("binary_sensor.smoke_detector_smoke")).on, true);
  pass(8_000);
  assert.equal((await valueOf("binary_sensor.smoke_detector_smoke")).on, false);
});

test("a switch flips, whichever way it is", async () => {
  const { command, tell } = await page();
  assert.equal((await tell(LAMP, "turn_on")).on, true);
  assert.equal((await tell(LAMP, "toggle")).on, false);
  assert.equal((await tell(LAMP, "toggle")).on, true);
  assert.equal((await command({ entity_id: "media_player.tv", command: "toggle" })).status, 403);
});

/** Sends a request and gives its status and its body. */
async function api(window, method, path, body) {
  const response = await window.fetch(path, { method, ...(body && { body: JSON.stringify(body) }) });
  return { status: response.status, body: response.status === 204 ? null : await response.json() };
}

/** The page behind a dashboard's address. */
const framed = async (src) => (await resolveObjectURL(src.split("#")[0])).text();

const PAGE = `<!doctype html>
<link rel="stylesheet" href="style.css"><button data-irori-ask>Change</button>
<script type="module" src="app.js"></script>
`;
const FILES = {
  "index.html": PAGE,
  "style.css": "button { color: red }\n",
  "app.js": 'import { irori } from "/irori/v1/irori.js";\nimport { two } from "./two.js";\nirori.ready();\n',
  "two.js": "export const two = 2;\n",
};
const DESCRIPTION = { name: "Lights", icon: "M4 4h16", bridge: 1, entities: [], control: ["light.*"] };

test("the sample dashboard is the one in examples/", async () => {
  const { window } = await page();
  const { body: list } = await api(window, "GET", "/api/dashboards");
  assert.deepEqual(list.map(({ id, src, saved }) => [id, src, saved]), [["at_a_glance", "/boards/at_a_glance/", true]]);
  const { body } = await api(window, "GET", "/api/dashboards/at_a_glance");
  const example = join(import.meta.dirname, "../examples/dashboards/at_a_glance/app.js");
  assert.equal(body.files["app.js"], await readFile(example, "utf8"));
});

test("a dashboard is made, saved, renamed, restored and deleted", async () => {
  const { window } = await page();
  const made = await api(window, "POST", "/api/dashboards");
  assert.equal(made.status, 201);
  const one = `/api/dashboards/${made.body.id}`;
  assert.match(made.body.id, /^[a-z][a-z0-9]{9}$/);
  assert.deepEqual([(await api(window, "GET", one)).status, (await api(window, "GET", `${one}/draft`)).body.n], [404, 0]);
  assert.equal((await api(window, "PUT", one, { dashboard: { ...DESCRIPTION, name: " " }, files: FILES })).status, 422);
  assert.equal((await api(window, "PUT", one, { dashboard: DESCRIPTION, files: {} })).status, 422);
  assert.deepEqual((await api(window, "PUT", one, { dashboard: DESCRIPTION, files: FILES })).body, { version: 1, warnings: [] });
  assert.equal((await api(window, "GET", `${one}/draft`)).status, 404);

  const entry = (await api(window, "GET", "/api/dashboards")).body.at(-1);
  assert.deepEqual([entry.id, entry.saved, entry.version, entry.name], [made.body.id, true, 1, "Lights"]);
  const text = await framed(entry.src);
  // The page adds `?draft=1` to a draft's address.
  assert.match(entry.src, /^blob:.*#$/);
  assert.match(text, /^<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src https:\/\/try\.example data:;/);
  assert.match(text, /<style>button \{ color: red \}/);
  assert.match(text, /from "https:\/\/try\.example\/irori\/v1\/irori\.js"/);
  assert.match(text, /from "data:text\/javascript[^"]*export%20const%20two/);
  assert.equal((await api(window, "GET", "/api/dashboards")).body.at(-1).src, entry.src);

  assert.deepEqual((await api(window, "PATCH", one, { name: "Lamps" })).body, { version: 2 });
  assert.deepEqual((await api(window, "POST", `${one}/versions/1/restore`)).body, { version: 3 });
  assert.equal((await api(window, "GET", one)).body.dashboard.name, "Lights");
  assert.deepEqual((await api(window, "GET", `${one}/versions`)).body.map(({ version }) => version), [3, 2, 1]);
  assert.equal((await api(window, "DELETE", one)).status, 204);
  assert.equal((await api(window, "GET", "/api/dashboards")).body.length, 1);
});

test("the network map has the networks of every extension that draws one", async () => {
  const { window, pass } = await page();
  const networks = async () => (await api(window, "GET", "/api/network")).body.networks;
  const drawn = await networks();
  assert.ok(drawn.length > 8);
  for (const { extension, nodes, links, scanned_at } of drawn) {
    const ids = nodes.map(({ id }) => id);
    assert.ok(links.every(({ from, to }) => ids.includes(from) && ids.includes(to)), extension);
    if (scanned_at) assert.ok(Date.now() - Date.parse(scanned_at) < 600_000, extension);
  }
  const said = follow(window);
  await said.next();
  assert.equal((await window.fetch("/api/extensions/demo/actions/scan_network", { method: "POST" })).status, 204);
  const demo = async () => (await api(window, "GET", "/api/home")).body.extensions.demo;
  assert.ok((await demo()).open_actions.scan_network);
  pass(4_000);
  assert.deepEqual((await demo()).open_actions, {});
});

test("helpers are checked, previewed and made by Irori's own rules, and work", async () => {
  const { window, tell, valueOf, pass, command } = await page();
  const warm = { name: "Too warm", source: "sensor.outside_temperature", above: -50 };
  const check = await api(window, "POST", "/api/helpers/thresholds/check", warm);
  assert.deepEqual(check.body.entities, ["binary_sensor.too_warm"]);
  const wrong = await api(window, "POST", "/api/helpers/thresholds/check", { name: "Too warm", source: "sensor.outside_temperature" });
  assert.equal(wrong.status, 400);
  assert.match(wrong.body.error, /above|below/);
  const preview = await api(window, "POST", "/api/helpers/thresholds/preview", { ...warm, name: "" });
  assert.equal(preview.body.computed, true);
  assert.equal(preview.body.states.at(-1).state.on, true);

  assert.equal((await api(window, "POST", "/api/helpers/thresholds", warm)).status, 201);
  assert.deepEqual((await api(window, "POST", "/api/helpers/thresholds", warm)).body.entities, ["binary_sensor.too_warm_2"]);
  assert.equal((await valueOf("binary_sensor.too_warm")).on, true);

  const group = { name: "Lamps", kind: "light", members: [LAMP] };
  await api(window, "POST", "/api/helpers/groups", group);
  await tell(LAMP, "turn_off");
  await command({ entity_id: "light.lamps", command: "turn_on" });
  assert.equal((await valueOf(LAMP)).on, true);
  for (let i = 0; i < 50 && !(await valueOf("light.lamps")).on; i += 1) await new Promise((done) => setTimeout(done, 10));
  assert.equal((await valueOf("light.lamps")).on, true);

  await api(window, "POST", "/api/helpers/timers", { name: "Eggs", duration: 60 });
  assert.equal((await tell("timer.eggs", "start")).state, "active");
  pass(60_000);
  assert.equal((await valueOf("timer.eggs")).state, "idle");
  assert.equal((await valueOf("event.eggs")).event_type, "finished");
  await api(window, "POST", "/api/helpers/toggles", { name: "Guests" });
  assert.equal((await tell("switch.guests", "toggle")).on, true);
  await api(window, "POST", "/api/helpers/counters", { name: "Rings" });
  assert.equal((await tell("number.rings", "increment")).value, 1);

  await api(window, "POST", "/api/helpers/lists", { name: "Shopping" });
  await command({ entity_id: "todo.shopping", command: "add_item", data: { item: "Milk" } });
  await command({ entity_id: "todo.shopping", command: "add_item", data: { item: "Bread" } });
  await command({ entity_id: "todo.shopping", command: "update_item", data: { item: "milk", status: "completed" } });
  const list = await valueOf("todo.shopping");
  assert.deepEqual([list.open, list.items.map(({ text, done }) => [text, done])], [1, [["Milk", true], ["Bread", false]]]);
  await command({ entity_id: "todo.shopping", command: "remove_completed_items" });
  assert.deepEqual((await valueOf("todo.shopping")).items.map(({ text }) => text), ["Bread"]);

  assert.equal((await api(window, "GET", "/api/helpers")).body.length, 8);
  assert.equal((await api(window, "PATCH", "/api/entities/timer.eggs", { name: "Tea" })).status, 204);
  assert.equal((await api(window, "DELETE", "/api/helpers/timers/eggs")).status, 204);
  const { entities } = (await api(window, "GET", "/api/home")).body;
  assert.ok(!entities.some(({ id }) => id.endsWith(".eggs")));
});

test("rooms and floors are kept, and the plan is saved when Irori would save it", async () => {
  const { window } = await page();
  const home = async () => (await api(window, "GET", "/api/home")).body;
  assert.equal((await api(window, "POST", "/api/areas", { name: "The study", floor: "ground" })).body.id, "the_study");
  assert.equal((await api(window, "POST", "/api/areas", { name: "The study" })).body.id, "the_study_2");
  await api(window, "PATCH", "/api/areas/the_study", { name: "Study" });
  const { floorplan, areas, devices } = await home();
  assert.equal(areas.find(({ id }) => id === "the_study").name, "Study");
  const level = floorplan.floors.ground;
  const { device, at: [x, y] } = level.devices.find(({ device: id }) => id);
  level.areas = [{ ...level.areas[0], area: "the_study", points: [[x - 5, y - 5], [x + 5, y - 5], [x + 5, y + 5], [x - 5, y + 5]] }];
  assert.ok(devices.find(({ id }) => id === device).area_id !== "the_study");
  assert.equal((await api(window, "PUT", "/api/floorplan", floorplan)).body.placed >= 1, true);
  assert.equal((await home()).devices.find(({ id }) => id === device).area_id, "the_study");
  level.walls.push({ from: [0, 0], to: [0, 0], thickness: 10 });
  const bad = await api(window, "PUT", "/api/floorplan", floorplan);
  assert.equal(bad.status, 400);
  assert.match(bad.body.error, /starts and ends in the same place/);
  assert.equal((await api(window, "DELETE", "/api/areas/the_study")).status, 204);
  assert.equal((await home()).devices.find(({ id }) => id === device).area_id, undefined);
});

test("every camera of the Demo has a picture for the dashboard", async () => {
  const { window } = await page();
  const { entities } = await (await window.fetch("/api/home")).json();
  const cameras = entities.filter(({ id, protocol }) => protocol === "demo" && id.startsWith("camera."));
  assert.equal(cameras.length, 5);
  for (const { id } of cameras) {
    const picture = await window.fetch(`/api/entities/${id}/picture`);
    assert.equal(picture.headers.get("content-type"), "image/svg+xml", id);
    assert.match(await picture.text(), /^<svg /);
  }
});

test("there is no terminal, no Claude account, and no assistant unless it was built with one", async () => {
  const { window, passed } = await page();
  for (const [method, path] of [
    ["POST", "/api/terminal"],
    ["PUT", "/api/assistant"],
    ["POST", "/api/assistant/install"],
    ["POST", "/api/assistant/claude/check"],
    ["POST", "/api/assistant/claude/install"],
  ]) {
    assert.equal((await window.fetch(path, { method })).status, 403, `${method} ${path}`);
  }
  // As in an Irori where nobody has set up the assistant.
  const status = await (await window.fetch("/api/assistant")).json();
  assert.deepEqual([status.ready, status.connections], [false, []]);
  assert.match(status.detail, /not set up yet/);
  const { events } = await converse(window, "general", "Hello?");
  assert.match(events[0].error, /not set up yet/);
  assert.deepEqual(await follow(window, "/api/terminal/ws").next(), { closed: 1006 });
  assert.deepEqual(passed, ["/demo/snapshot.json"]);
});

/** What a chat says to a question, and what is kept of it. */
async function converse(window, scope, message, more = {}) {
  const response = await window.fetch("/api/assistant/turns", {
    method: "POST",
    body: JSON.stringify({ scope, message, ...more }),
  });
  const events = (await response.text()).trim().split("\n\n").map((event) => JSON.parse(event.slice(6)));
  const kept = await (await window.fetch(`/api/assistant/transcript/${scope.replace(":", "%3A")}`)).json();
  return { events, answer: events.map(({ delta }) => delta ?? "").join(""), turns: kept.turns };
}

test("a demo built with an assistant asks the relay, and only when somebody asks", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }) });
  const { window, passed, tell } = await page("/floorplan", env);
  assert.equal((await (await window.fetch("/api/assistant")).json()).ready, true);
  // The page says what a chat is for: nothing is in it until somebody asks.
  const empty = await (await window.fetch("/api/assistant/transcript/general")).json();
  assert.deepEqual(empty, { turns: [], pending: null, context: null });
  assert.deepEqual(passed, ["/demo/snapshot.json"]);

  await tell(LAMP, "turn_off");
  const first = await converse(window, "general", "Is the living room lamp on?");
  assert.match(first.answer, /Living room lamp: off/);
  assert.deepEqual(first.events.at(-1), { done: true });
  assert.equal(first.turns.length, 2);
  // The question, and the engine that says what the automations are.
  assert.deepEqual(passed, ["/demo/snapshot.json", "/demo/automations.wasm", RELAY]);
  const [{ content }] = asked[0].input.messages;
  assert.match(content, /Outside temperature|Garden/);
  assert.match(content, /Foyer door lock: (un)?locked \(since \d\d:\d\d\)/);
  assert.doesNotMatch(content, /undefined|null|NaN|\[object/);

  await converse(window, "general", "And the kitchen?");
  const roles = asked[1].input.messages.map(({ role }) => role);
  assert.deepEqual(roles, ["system", "user", "assistant", "user"]);

  await window.fetch("/api/assistant/transcript/general", { method: "DELETE" });
  assert.equal((await (await window.fetch("/api/assistant/transcript/general")).json()).turns.length, 0);
});

test("the whole home and every device fit in a question", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }), VISITOR_LIMIT: "1000" });
  const { window } = await page("/floorplan", env);
  const { devices } = await (await window.fetch("/api/home")).json();
  const pages = ["general", "floorplan:ground", "dashboard:at_a_glance", "helpers", "settings"];
  for (const scope of [...pages, ...devices.map(({ id }) => `device:${id}`)]) {
    const { answer } = await converse(window, scope, "What is this?");
    assert.match(answer, /pretend model/, scope);
  }
  const homes = asked.map(({ input }) => input.messages[0].content);
  // The relay takes 90,000 characters, and what is over that is cut off.
  for (const [at, scope] of pages.entries()) {
    const [, home] = homes[at].split(/The person is looking at: .*\n\n/);
    assert.ok(home.length < 80_000, `${scope}: ${home.length} characters`);
  }
  assert.match(homes[2], /```file:app\.js\n[^]*light\.living_room_lamp "Living room lamp"[^]*# Writing an Irori dashboard/);
  assert.match(homes[3], /room_thermostats: [^]*sensor\.outside_temperature/);
  assert.match(homes[4], /Installed extensions, all running: Demo \d/);
  assert.ok(homes.some((home) => /last 24 hours: lowest/.test(home)));
  // An event has its date, and the model has today's to compare it with.
  assert.match(homes[0], /It is \w+[ ,]+\d+ \w+ \d{4}/);
  assert.match(homes[0], /- Calendars Family: (next event|on now): [\w ]+, \d{4}-\d\d-\d\d from \d\d:\d\d to \d\d:\d\d/);
  assert.match(homes[0], /to do: Milk, Dishwasher tablets, Cat food; done: Coffee/);
  assert.match(homes[0], /- Weather forecast: [\w-]+, -?[\d.]+ °C/);
  const lock = homes.find((home) => home.includes("Foyer door lock, in Foyer:"));
  assert.match(lock, /\* at \d\d:\d\d it became locked, for \d+ min until now\n {2}\* at \d\d:\d\d it became unlocked, for \d+ min\n/);
  assert.ok(homes.filter((_, at) => at !== 2 && at !== 3).every((home) => !/undefined|null|NaN|\[object/.test(home)));
});

test("when the model can't be asked, the page is told why, and nothing is kept", async () => {
  const { env } = pretendCloudflare({ VISITOR_LIMIT: "1" });
  const { window } = await page("/floorplan", env);
  await converse(window, "general", "Is a light on?");
  const { events, turns } = await converse(window, "general", "Is a light on?");
  assert.match(events[0].error, /today's limit/);
  assert.equal(turns.length, 2);
});

/** A page whose model says `answers`, in order. */
async function saying(...answers) {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked, answers }), VISITOR_LIMIT: "100" });
  return { asked, ...(await page("/floorplan", env)) };
}

const block = (head, text) => `\`\`\`${head}\n${text.replace(/\n?$/, "\n")}\`\`\`\n`;

test("the assistant writes a new dashboard, and one it changes keeps the rest", async () => {
  const described = block("file:dashboard.json", JSON.stringify(DESCRIPTION));
  const files = Object.entries(FILES).map(([path, text]) => block(`file:${path}`, text)).join("\n");
  const { window, asked } = await saying(
    `Here are your lights.\n${files}`,
    `Again.\n${files}${described}`,
    `Now blue.\n${block("edit:style.css", "<<<<\nbutton { color: red }\n====\nbutton { color: blue }\n>>>>")}`,
  );
  const { id } = (await api(window, "POST", "/api/dashboards")).body;
  const first = await converse(window, `dashboard:${id}`, "All my lights");
  // Without a name of its own it was refused, and the model put that right.
  assert.match(asked[1].input.messages.at(-1).content, /name of its own/);
  assert.match(first.answer, /^Here are your lights\.\s+Again\.\s*$/);
  assert.ok(first.events.some(({ building }) => building?.files[0][0] === "index.html"));
  assert.deepEqual(first.events.find(({ dashboard }) => dashboard).dashboard, { id, n: 1 });
  const draft = (await api(window, "GET", `/api/dashboards/${id}/draft`)).body;
  assert.deepEqual([draft.dashboard.name, draft.files], ["Lights", FILES]);

  const second = await converse(window, `dashboard:${id}`, "Make it blue");
  assert.deepEqual(second.events.find(({ dashboard }) => dashboard).dashboard, { id, n: 2 });
  const changed = (await api(window, "GET", `/api/dashboards/${id}/draft`)).body;
  assert.deepEqual(changed.files, { ...FILES, "style.css": "button { color: blue }\n" });
  assert.equal((await api(window, "GET", "/api/dashboards")).body.length, 2);
  assert.equal((await api(window, "DELETE", `/api/dashboards/${id}/draft`)).status, 204);
  assert.equal((await api(window, "GET", "/api/dashboards")).body.length, 1);
});

test("a change that can't be made is said to be one, and leaves the dashboard alone", async () => {
  const wrong = `Done!\n${block("edit:app.js", "<<<<\nno such line\n====\nanother\n>>>>")}`;
  const { window, asked } = await saying(wrong, wrong, wrong);
  const { events, turns } = await converse(window, "dashboard:at_a_glance", "Change it");
  assert.equal(asked.length, 3);
  assert.match(events.find(({ error }) => error).error, /not in app\.js/);
  assert.deepEqual(turns, []);
  assert.equal((await api(window, "GET", "/api/dashboards/at_a_glance/draft")).status, 404);
});

test("an edit that fits in two places is refused, not made in the first", async () => {
  const line = "  watch([entity], () => {";
  const { window, asked } = await saying(
    `Done.\n${block("edit:app.js", `<<<<\n${line}\n====\n  // here\n${line}\n>>>>`)}`,
    // The same lines, indented another way.
    `Done.\n${block("edit:app.js", `<<<<\n${line.trim()}\n====\n  // here\n${line}\n>>>>`)}`,
    `Now it is.\n${block("edit:app.js", `<<<<\n  const word = h("span", { class: "muted" });\n  const press = () => {\n====\n  // here\n  const word = h("span", { class: "muted" });\n  const press = () => {\n>>>>`)}`,
  );
  await converse(window, "dashboard:at_a_glance", "Change the tiles");
  assert.equal(asked.length, 3);
  for (const { input } of asked.slice(1)) assert.match(input.messages.at(-1).content, /app\.js more than once/);
  const { files } = (await api(window, "GET", "/api/dashboards/at_a_glance/draft")).body;
  assert.equal(files["app.js"].split("// here").length, 2);
  assert.match(files["app.js"], /function tile\(entity\) \{\n.*\n {2}\/\/ here\n/);
});

test("a dashboard's description is edited as the model was shown it, one edit after another", async () => {
  const { dashboard } = (await api((await page()).window, "GET", "/api/dashboards/at_a_glance")).body;
  const { people, ...shown } = dashboard;
  const edit = (before, after) => block("edit:dashboard.json", `<<<<\n${before}\n====\n${after}\n>>>>`);
  const { window, asked } = await saying(
    `Done.\n${edit(JSON.stringify(shown), JSON.stringify({ ...shown, name: "Downstairs" }))}${edit('"theme":"auto"', '"theme":"dark"')}`,
  );
  await converse(window, "dashboard:at_a_glance", "Call it Downstairs, and make it dark");
  assert.equal(asked.length, 1);
  assert.ok(asked[0].input.messages[0].content.includes(JSON.stringify(shown)));
  const draft = (await api(window, "GET", "/api/dashboards/at_a_glance/draft")).body.dashboard;
  assert.deepEqual(draft, { ...dashboard, name: "Downstairs", theme: "dark" });
});

test("a dashboard deleted while the assistant changes it ends the answer", async () => {
  const change = `Done.\n${block("edit:style.css", "<<<<\n* { box-sizing: border-box; }\n====\n* { }\n>>>>")}`;
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked, answers: [change, change, change], pause: 2 }), VISITOR_LIMIT: "100" });
  const { window } = await page("/floorplan", env);
  const response = await window.fetch("/api/assistant/turns", {
    method: "POST",
    body: JSON.stringify({ scope: "dashboard:at_a_glance", message: "Change it" }),
  });
  const reader = response.body.getReader();
  await reader.read();
  assert.equal((await api(window, "DELETE", "/api/dashboards/at_a_glance")).status, 204);
  let rest = "";
  for (let piece = await reader.read(); !piece.done; piece = await reader.read()) rest += new TextDecoder().decode(piece.value);
  assert.doesNotMatch(rest, /error/);
  assert.equal(asked.length, 1);
  const kept = await (await window.fetch("/api/assistant/transcript/dashboard%3Aat_a_glance")).json();
  assert.deepEqual(kept.turns, []);
});

/** What the sample dashboard warns of, when its entities are in these states. */
async function warnings(entities) {
  const source = await read("../examples/dashboards/at_a_glance/app.js");
  const logic = source.slice(source.indexOf("const states"), source.indexOf("// ---- Drawing"));
  const home = { devices: [], areas: [], entities: entities.map(([id, device_class]) => ({ id, name: id, capabilities: { device_class } })) };
  const now = entities.map(([id, , availability, state]) => [id, { availability, state }]);
  const run = `${logic}\nhome = ${JSON.stringify(home)};\nfor (const [id, state] of ${JSON.stringify(now)}) states.set(id, state);\nJSON.stringify(alerts().map(({ text }) => text));`;
  return JSON.parse(vm.runInNewContext(run));
}

test("the sample dashboard doesn't call a home secure when it can't reach a lock or a sensor", async () => {
  assert.deepEqual(await warnings([
    ["lock.front", null, "available", { state: "locked" }],
    ["binary_sensor.back", "door", "available", { on: false }],
  ]), []);
  assert.deepEqual(await warnings([
    ["lock.front", null, "unavailable", { state: "locked" }],
    ["lock.side", null, "unavailable", { state: "unlocked" }],
    ["binary_sensor.back", "door", "unavailable", null],
    ["cover.gate", "gate", "unavailable", { state: "closed" }],
    ["binary_sensor.smoke", "smoke", "unavailable", { on: false }],
  ]), ["binary_sensor.smoke", "binary_sensor.back", "lock.front", "lock.side", "cover.gate"].map((id) => `${id} not responding`));
  // One that was just added has not said how it is.
  assert.deepEqual(await warnings([
    ["lock.front", null, "available", null],
    ["cover.gate", "gate", "available", null],
    ["binary_sensor.back", "door", "available", null],
  ]), ["binary_sensor.back", "lock.front", "cover.gate"].map((id) => `${id} state unknown`));
});

test("each press on the sample dashboard's thermostat counts, however slow it is to answer", async () => {
  const source = await read("../examples/dashboards/at_a_glance/app.js");
  const card = source.slice(source.indexOf("function thermostat"), source.indexOf("/** What is playing"));
  const sent = [];
  const timers = [];
  const target = { current_temperature: 19, target_temperature: 20, hvac_mode: "heat" };
  const context = {
    sent, target, taken: true,
    setTimeout: (run) => timers.push(run),
    h: (tag, given = {}, ...inside) => ({ ...given, inside, classList: { toggle() {} } }),
    watch: (_, redraw) => { context.redraw = redraw; redraw(); },
    tell: async (_, command, { temperature }) => { sent.push(temperature); return context.taken; },
    value: () => target, available: () => true, nameOf: () => "Hall", degrees: String, spark() {},
  };
  const { inside: [, { inside: [, { inside: [, shown, more] }] }] } =
    vm.runInNewContext(`${card}\nthermostat({ capabilities: {} })`, context);
  const settled = () => new Promise(setImmediate);
  for (let i = 0; i < 4; i += 1) more.onclick();
  assert.deepEqual([sent, shown.textContent], [[20.5, 21, 21.5, 22], "22"]);
  // It says where it is on the way, and then that it is there.
  target.target_temperature = 20.5;
  context.redraw();
  assert.equal(shown.textContent, "22");
  target.target_temperature = 22;
  context.redraw();
  target.target_temperature = 18;
  context.redraw();
  assert.equal(shown.textContent, "18");
  // One that doesn't do as asked shows what it has: at once when it refuses, else after a while.
  context.taken = false;
  more.onclick();
  await settled();
  assert.equal(shown.textContent, "18");
  context.taken = true;
  more.onclick();
  await settled();
  assert.equal(shown.textContent, "18.5");
  timers.forEach((run) => run());
  await settled();
  assert.equal(shown.textContent, "18");
});

test("the assistant fills in the helper builder", async () => {
  const helper = (source) => block("helper", JSON.stringify({ kind: "thresholds", name: "Too warm", settings: { source, above: 26 } }));
  const { window, asked } = await saying(`It turns on above 26.\n${helper("sensor.nowhere")}`, `Now it does.\n${helper("sensor.outside_temperature")}`);
  const { events, answer } = await converse(window, "helpers", "Tell me when it is warm");
  assert.match(asked[1].input.messages.at(-1).content, /not entities in the home: sensor\.nowhere/);
  assert.deepEqual(events.find((event) => event.helper).helper, {
    kind: "thresholds",
    name: "Too warm",
    settings: { source: "sensor.outside_temperature", above: 26 },
    entities: ["binary_sensor.too_warm"],
  });
  assert.doesNotMatch(answer, /```|thresholds/);
  // A thermostat is an entity, but not a number to compare with.
  const again = await saying(helper("climate.thermostat"), helper("sensor.outside_temperature"));
  await converse(again.window, "helpers", "Tell me when it is warm");
  assert.match(again.asked[1].input.messages.at(-1).content, /climate\.thermostat is not saying a number/);
  assert.equal((await api(window, "GET", "/api/helpers")).body.length, 1);
});

const SUNSET = {
  id: "any", name: "Lamp at sunset",
  nodes: {
    sunset: { type: "trigger", trigger: { type: "sun", event: "sunset" } },
    lamp: { type: "call", service: "light.turn_on", entity: LAMP },
  },
  wires: [["sunset", "lamp"]],
};

test("the assistant puts a new automation on the canvas, checked and not saved", async () => {
  const wrong = structuredClone(SUNSET);
  wrong.nodes.lamp.entity = "light.nowhere";
  const { window, asked } = await saying(
    `A lamp.\n${block("flow", JSON.stringify(wrong))}`, `At sunset.\n${block("flow", JSON.stringify(SUNSET))}`);
  const { events, answer } = await converse(window, "new-automation", "Turn the lamp on at sunset");
  assert.match(asked[1].input.messages.at(-1).content, /light\.nowhere/);
  assert.equal(events.filter(({ flow }) => flow).length, 1);
  assert.deepEqual(events.find(({ flow }) => flow).flow.wires, SUNSET.wires);
  assert.doesNotMatch(answer, /```|wires/);
  assert.equal((await flowsOf(window)).length, 6);
});

test("the assistant knows an automation, and changes it on the canvas", async () => {
  const flow = JSON.parse(await read("snapshot.json")).flows.tv_time;
  flow.nodes.dim.data.brightness_pct = 5;
  // A model leaves these out.
  const { description, mode } = flow;
  delete flow.description;
  delete flow.mode;
  const { window, asked } = await saying(`Darker.\n${block("flow", JSON.stringify(flow))}`, "It has six.");
  const { events } = await converse(window, "automation:tv_time", "Make it darker");
  const told = asked[0].input.messages[0].content;
  assert.ok(told.includes("Dim the lights for TV") && told.includes('"brightness_pct":20'));
  const { flow: shown } = events.find((event) => event.flow);
  assert.equal(shown.nodes.dim.data.brightness_pct, 5);
  assert.deepEqual([shown.description, shown.mode], [description, mode]);
  assert.equal((await app(window, "flow.source", { id: "tv_time" })).flow.nodes.dim.data.brightness_pct, 20);
  await converse(window, "general", "Which automations are there?");
  assert.match(asked[1].input.messages[0].content, /The home's automations:\n(- .*\n?){6}/);
});

test("what the assistant leaves out of an automation stays, and what it takes away goes", async () => {
  const saved = {
    id: "wink", name: "Wink", description: "Turns the lamp off.", mode: { type: "queued", max: 3 }, callable: {},
    nodes: { asked: { type: "trigger", trigger: { type: "called" } }, off: { type: "call", service: "light.turn_off", entity: LAMP } },
    wires: [["asked", "off"]],
  };
  const { nodes, wires } = saved;
  const at = { type: "trigger", trigger: { type: "time", at: "07:00" } };
  const { window } = await saying(...[
    { id: "wink", name: "Wink", nodes, wires },
    { id: "wink", name: "Wink", description: null, mode: "single", nodes: { ...nodes, asked: at }, wires },
  ].map((flow) => `Done.\n${block("flow", JSON.stringify(flow))}`));
  await app(window, "flows.save", { flow: saved });
  const change = async () =>
    (await converse(window, "automation:wink", "Change it")).events.find(({ flow }) => flow)?.flow;
  const kept = await change();
  assert.deepEqual([kept?.description, kept?.mode, kept?.callable], [saved.description, saved.mode, {}]);
  const gone = await change();
  assert.deepEqual([gone?.description, gone?.mode, gone?.callable], [undefined, undefined, undefined]);
});

test("the assistant draws on the plan being edited, and makes the room first", async () => {
  const rooms = block("rooms", '[{"op":"add_area","name":"Study"},{"op":"remove_area","area":"kitchen"}]');
  const plan = block("plan", '[{"op":"add_wall","from":[2000,0],"to":[2400,0]},{"op":"trace_area","area":"study","points":[[2000,0],[2400,0],[2400,300]]}]');
  const { window } = await saying(`A study on the right.\n${rooms}${plan}`);
  const { floorplan } = (await api(window, "GET", "/api/home")).body;
  const { events } = await converse(window, "floorplan:ground", "Add a study", { plan: floorplan });
  const next = events.find((event) => event.plan).plan.floors.ground;
  assert.equal(next.walls.length, floorplan.floors.ground.walls.length + 1);
  assert.ok(next.areas.some(({ area }) => area === "study"));
  assert.deepEqual(events.find(({ confirm }) => confirm).confirm, [{ kind: "area", id: "kitchen", name: "Kitchen" }]);
  const home = (await api(window, "GET", "/api/home")).body;
  assert.ok(home.areas.some(({ id }) => id === "study") && home.areas.some(({ id }) => id === "kitchen"));
  assert.deepEqual(home.floorplan, floorplan);
});

test("a list of rooms with a mistake in it adds none, so writing it again adds each once", async () => {
  const add = '{"op":"add_floor","name":"Attic","level":1},{"op":"add_area","name":"Study","floor":"attic"}';
  const wrong = ['{"op":"remove_area","area":"nowhere"}', '{"op":"add_area","name":" "}'];
  const { window, asked } = await saying(
    ...wrong.map((op) => `One.\n${block("rooms", `[${add},${op}]`)}`),
    `Two.\n${block("rooms", `[${add}]`)}`,
  );
  const { floorplan } = (await api(window, "GET", "/api/home")).body;
  await converse(window, "floorplan:ground", "Add a study in the attic", { plan: floorplan });
  assert.equal(asked.length, 3);
  assert.match(asked[1].input.messages.at(-1).content, /no room `nowhere`/);
  const { areas, floors } = (await api(window, "GET", "/api/home")).body;
  assert.deepEqual(areas.filter(({ name }) => name === "Study"), [{ id: "study", name: "Study", floor_id: "attic" }]);
  assert.equal(floors.filter(({ name }) => name === "Attic").length, 1);
});

test("other code in an answer stays in it", async () => {
  const text = "Use this:\n```toml\nname = 1\n```\nThat is all.";
  const { window } = await saying(text);
  assert.equal((await converse(window, "general", "How?")).answer, text);
});

test("the assistant can't be set up, installed or used elsewhere", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }) });
  const { window } = await page("/floorplan", env);
  for (const [method, path] of [
    ["PUT", "/api/assistant"],
    ["POST", "/api/assistant/check"],
    ["POST", "/api/assistant/install"],
    ["POST", "/api/assistant/claude/check"],
    ["POST", "/api/assistant/claude/install"],
    ["POST", "/api/terminal"],
  ]) {
    assert.equal((await window.fetch(path, { method })).status, 403, `${method} ${path}`);
  }
  const { events } = await converse(window, "automation:nowhere", "Turn it on at sunset");
  assert.match(events[0].error, /does not exist/);
  assert.equal(asked.length, 0);
});

test("everything has a day behind it that ends at what it says now", async () => {
  const { window } = await page();
  const { entities, states } = await (await window.fetch("/api/home")).json();
  let charts = 0;
  for (const now of states) {
    const id = now.entity_id;
    const { entity, states: day } = await (await window.fetch(`/api/history/${id}`)).json();
    assert.equal(entity, id);
    if (!now.state) continue;
    assert.deepEqual(day.at(-1), now, id);
    const times = day.map((state) => Date.parse(state.last_changed));
    assert.ok(times.every((at, i) => i === 0 || at > times[i - 1]), `${id} is in order`);
    assert.ok(times.at(-1) - times[0] <= 24 * 3_600_000, id);
    for (const { state } of day) {
      assert.equal(state.kind, now.state.kind, id);
      assert.equal(typeof state.value, typeof now.state.value, id);
      if (typeof state.value !== "number") continue;
      assert.ok(Number.isFinite(state.value), id);
      const { unit } = entities.find((entity) => entity.id === id).capabilities;
      if (unit === "%") assert.ok(state.value >= 0 && state.value <= 100, `${id} ${state.value}`);
      if (["W", "lx", "ppm", "kWh"].includes(unit)) assert.ok(state.value >= 0, `${id} ${state.value}`);
    }
    if (day.length > 20) charts += 1;
  }
  assert.ok(charts > 40, `${charts} have a chart worth looking at`);
});

test("sensors have hours for the week, the month and the year, and nothing else has", async () => {
  const { window } = await page();
  const ago = (days) => encodeURIComponent(new Date(Date.now() - days * 86_400_000).toISOString());
  const hours = async (id, days) =>
    (await (await window.fetch(`/api/history/${id}/summary?since=${ago(days)}`)).json()).points;
  for (const [days, least] of [[7, 166], [30, 718], [365, 8758]]) {
    const points = await hours("sensor.outside_temperature", days);
    assert.ok(points.length >= least && points.length <= least + 2, `${days}: ${points.length}`);
    assert.ok(points.every(({ value, min, max }) => min <= value + 0.01 && value <= max + 0.01));
  }
  const made = await hours("sensor.echonet_fe00000b02020202020202020202020202_027901_energy_generat", 7);
  assert.ok(made.every(({ value }) => value >= 0) && made.some(({ value }) => value > 0.5));
  assert.ok(made.some(({ value }) => value === 0), "no sun at night");
  assert.deepEqual(await hours(LAMP, 7), []);
  assert.equal((await window.fetch("/api/history/sensor.power/summary")).status, 422);
  assert.equal((await window.fetch("/api/history/sensor.nowhere")).status, 404);
});

test("what a visitor does is added to the day", async () => {
  const { window, tell } = await page();
  const day = async () => (await (await window.fetch(`/api/history/${LAMP}`)).json()).states;
  const before = await day();
  await tell(LAMP, "toggle");
  const after = await day();
  assert.equal(after.length, before.length + 1);
  assert.equal(after.at(-1).state.on, !before.at(-1).state.on);
});

test("a device's activity is newest first, without readings unless asked, and says what a visitor did", async () => {
  const { window, tell } = await page();
  const { devices, entities } = await (await window.fetch("/api/home")).json();
  const ask = async (id, query = "") => (await window.fetch(`/api/devices/${id}/activity${query}`)).json();
  let withLines = 0;
  for (const { id } of devices) {
    const { changes } = await ask(id);
    const times = changes.map(({ state }) => Date.parse(state.last_updated));
    assert.ok(times.every((at, i) => i === 0 || at <= times[i - 1]), id);
    for (const { state } of changes) {
      const entity = entities.find((entity) => entity.id === state.entity_id);
      assert.equal(entity.device_id, id);
      assert.notEqual(entity.capabilities.value_type, "number");
    }
    if (changes.length) withLines += 1;
  }
  assert.ok(withLines > 5, `${withLines} devices have activity`);

  const { device_id: lamp } = entities.find((entity) => entity.id === LAMP);
  await tell(LAMP, "toggle");
  const [newest] = (await ask(lamp)).changes;
  assert.equal(newest.state.entity_id, LAMP);
  assert.equal(newest.by.kind, "person");

  const { device_id: outside } = entities.find((entity) => entity.id === "sensor.outside_temperature");
  assert.ok((await ask(outside, "?readings=true")).changes.length > (await ask(outside)).changes.length);
  assert.equal((await window.fetch("/api/devices/nowhere/activity")).status, 404);
});

test("a setting takes only the choices it has", async () => {
  const { command, tell } = await page();
  const id = "select.airgradient_0a1b2c3d4e5f_led_bar_mode";
  assert.equal((await tell(id, "select_option", { option: "pm" })).option, "pm");
  const other = { entity_id: id, command: "select_option", data: { option: "disco" } };
  assert.equal((await command(other)).status, 403);
});

test("every extension with devices is installed and running, and has some", async () => {
  const { window } = await page();
  const catalog = await (await window.fetch("/api/catalog")).json();
  const { devices } = await (await window.fetch("/api/home")).json();
  assert.ok(catalog.length > 10);
  assert.ok(catalog.every((entry) => entry.official && entry.icon && !entry.busy));
  for (const { id, state, installed } of catalog) {
    assert.ok(installed, id);
    assert.equal(state, "running", id);
    // Automations is an engine: it has no devices.
    assert.ok(id === "automations" || devices.some((device) => device.protocol === id), id);
    const log = await window.fetch(`/api/extensions/${id}/log`);
    assert.deepEqual(await log.json(), { lines: [] });
  }
  assert.equal((await window.fetch("/api/extensions/nowhere/log")).status, 403);
});

test("everything else is refused, and nothing under /api reaches the network", async () => {
  const { window, passed, command } = await page();
  for (const [method, path] of [
    ["GET", "/api/made-up-later"],
    ["POST", "/api/restart"],
    ["POST", "/api/extensions/zigbee/install"],
  ]) {
    const response = await window.fetch(path, { method });
    assert.equal(response.status, 403, path);
    assert.match((await response.json()).error, /not available in the demo/);
  }
  assert.equal((await command({ entity_id: "light.nowhere", command: "turn_on" })).status, 404);
  assert.equal((await command({ entity_id: LAMP, command: "explode" })).status, 403);
  assert.deepEqual(await follow(window, "/api/entities/camera.x/live").next(), { closed: 1006 });
  assert.deepEqual(passed, ["/demo/snapshot.json"]);
});

test("addresses that aren't the API's go through", async () => {
  const { window, passed } = await page();
  await window.fetch("/app.wasm");
  new window.WebSocket("wss://elsewhere.example/api/ws");
  assert.deepEqual(passed, ["/app.wasm", "wss://elsewhere.example/api/ws"]);
});

test("a bare address opens the floorplan", async () => {
  assert.deepEqual((await page("/")).replaced, ["/floorplan"]);
  assert.deepEqual((await page("/devices")).replaced, []);
});

const jsonOf = async (window, path, init) => (await window.fetch(path, init)).json();

test("a thermostat that heats and cools takes one temperature, or two when it does both", async () => {
  const { window, command, tell } = await page();
  const home = await jsonOf(window, "/api/home");
  const { id } = home.entities.find(({ capabilities }) => capabilities.target_temperature_range);
  const { target_temperature: before } = home.states.find((state) => state.entity_id === id).state;
  const both = await tell(id, "set_hvac_mode", { hvac_mode: "heat_cool" });
  assert.equal(both.target_temperature, undefined);
  assert.equal(both.target_temp_low, before);
  assert.ok(both.target_temp_high > before);
  const range = await tell(id, "set_temperature", { target_temp_low: 19, target_temp_high: 24 });
  assert.deepEqual([range.target_temp_low, range.target_temp_high], [19, 24]);
  assert.equal((await tell(id, "set_hvac_mode", { hvac_mode: "cool" })).target_temperature, 24);
  const heat = await tell(id, "set_hvac_mode", { hvac_mode: "heat" });
  assert.equal(heat.target_temperature, 19);
  assert.equal(heat.target_temp_low, undefined);
  // One set past the other takes it along, so the range is never upside down.
  for (const [hvac_mode, data, low, high] of [
    ["heat", { temperature: 30 }, 30, 30],
    ["cool", { temperature: 16 }, 16, 16],
    ["heat_cool", { target_temp_low: 22 }, 22, 22],
    ["heat_cool", { target_temp_high: 18 }, 18, 18],
    ["heat_cool", { target_temp_high: 24 }, 18, 24],
  ]) {
    await tell(id, "set_hvac_mode", { hvac_mode });
    await tell(id, "set_temperature", data);
    const set = await tell(id, "set_hvac_mode", { hvac_mode: "heat_cool" });
    assert.deepEqual([set.target_temp_low, set.target_temp_high], [low, high]);
  }
  for (const data of [{ target_temp_low: 25, target_temp_high: 20 }, { target_temp_low: 19, target_temp_high: 90 }]) {
    assert.equal((await command({ entity_id: id, command: "set_temperature", data })).status, 400);
  }
});

test("the calendars say what is on now or next, on the visitor's own days", async () => {
  const { window } = await page();
  const home = await jsonOf(window, "/api/home");
  const calendars = home.states.filter(({ state }) => state?.kind === "calendar");
  assert.equal(calendars.length, 2);
  for (const { entity_id, state } of calendars) {
    const at = (day, time) => new Date(`${day}T${time ?? "00:00:00"}`).getTime();
    const { on, event, next } = state;
    assert.equal(on, at(event.start, event.start_time) <= Date.now(), entity_id);
    assert.ok(at(event.end, event.end_time) > Date.now(), entity_id);
    assert.equal(next !== undefined, on, "the next one is said only while one is on");
    if (next) assert.ok(at(next.start, next.start_time) > Date.now());
  }
  // The extension's own code read the same events when it was captured.
  const { states } = JSON.parse(await read("devices/ical.json"));
  const agenda = await read("history.js");
  for (const { state } of states) assert.ok(agenda.includes(`"${state.event.summary}"`), state.event.summary);
});

test("the weather agrees with itself and with the thermometer outside", async () => {
  const { window, valueOf } = await page();
  const number = async (id) => (await valueOf(`sensor.${id}`)).value;
  const { temperature } = await valueOf("weather.met_no_forecast_weather");
  assert.equal(temperature, await number("outside_temperature"));
  assert.ok(await number("met_no_forecast_high_today") > await number("met_no_forecast_low_today"));
  assert.ok(await number("forecast_solar_forecast_solar_energy_tomorrow") > 0);
  assert.ok(await number("met_no_forecast_rain_tomorrow") >= 0);
  const { states } = await jsonOf(window, "/api/history/weather.met_no_forecast_weather");
  assert.ok(states.length > 10);
  assert.ok(states.every(({ state }) => state.kind === "weather"));
});

test("no state changed after it was last updated, whenever the page is opened", async () => {
  // The weather changes on the quarter hour, so the seconds after one are the hard ones: the
  // Automations engine stops at a home whose times are the wrong way round.
  const quarter = 15 * 60_000;
  const last = Math.floor(Date.now() / quarter) * quarter;
  for (const after of [0, 5_000, 60_000, quarter - 1]) {
    const { window } = await page("/floorplan", null, [], last + after);
    for (const state of (await jsonOf(window, "/api/home")).states) {
      const [changed, updated, reported] = ["last_changed", "last_updated", "last_reported"].map((key) => Date.parse(state[key]));
      assert.ok(changed <= updated && updated <= reported, `${state.entity_id}, ${after} ms after a quarter hour`);
    }
  }
});

test("the shopping list is there, and takes what a list takes", async () => {
  const { window, tell, valueOf } = await page();
  const [list] = await jsonOf(window, "/api/helpers");
  assert.equal(list.name, "Shopping list");
  const before = (await valueOf(list.entity_id)).items;
  assert.ok(before.some(({ done }) => done) && before.some(({ done }) => !done));
  const { items, open } = await tell(list.entity_id, "add_item", { item: "Bread" });
  assert.equal(new Set(items.map(({ id }) => id)).size, before.length + 1);
  const ticked = await tell(list.entity_id, "update_item", { item: items.at(-1).id, status: "completed" });
  assert.equal(ticked.open, open - 1);
  assert.equal((await window.fetch(`/api/helpers/lists/${list.id}`, { method: "DELETE" })).status, 204);
  assert.deepEqual(await jsonOf(window, "/api/helpers"), []);
});

test("Home Assistant's statistics are imported once", async () => {
  const { window } = await page();
  const path = "/api/extensions/homeassistant/history";
  const { entities: [sensor] } = await jsonOf(window, path);
  const take = () => jsonOf(window, path, { method: "POST", body: JSON.stringify({ entity_id: sensor.entity_id }) });
  const first = await take();
  assert.ok(first.hours > 0 && first.since < sensor.since);
  assert.equal((await take()).hours, 0);
  assert.equal((await jsonOf(window, path)).entities[0].since, first.since);
  assert.deepEqual((await jsonOf(window, "/api/extensions/mqtt/history")).entities, []);
});

test("the activity log has what a visitor changed, and how it went", async () => {
  const { window, command, tell } = await page();
  const log = (query = "") => jsonOf(window, `/api/audit?limit=100${query}`);
  const { entries: recorded } = await log();
  await tell(LAMP, "turn_off");
  await window.fetch("/api/areas", { method: "POST", body: JSON.stringify({ name: "Attic" }) });
  await command({ entity_id: "light.none", command: "turn_on" });
  // Neither a look nor something the demo doesn't have is a change.
  await window.fetch("/api/home");
  await window.fetch("/api/restart", { method: "POST" });
  const { entries } = await log();
  assert.equal(entries[0].id, recorded[0].id + 3);
  assert.deepEqual(entries.slice(0, 3).map(({ action, target, outcome }) => [action, target, outcome]), [
    ["command", "light.none", "failed"],
    ["room_added", undefined, "ok"],
    ["command", LAMP, "ok"],
  ]);
  assert.deepEqual((await log("&outcome=failed")).entries.map(({ target }) => target), ["light.none"]);
  const page2 = await jsonOf(window, "/api/audit?limit=2");
  assert.equal((await jsonOf(window, `/api/audit?limit=2&before=${page2.older}`)).entries[0].id, page2.older - 1);
});

test("where the home is and how long history is kept can be changed", async () => {
  const { window } = await page();
  for (const [path, body] of [
    ["/api/place", { time_zone: "Europe/Oslo" }],
    ["/api/recorder", { retain_days: 20 }],
  ]) {
    assert.equal((await window.fetch(path)).status, 200);
    assert.deepEqual(await jsonOf(window, path, { method: "PUT", body: JSON.stringify(body) }), body);
    assert.deepEqual(await jsonOf(window, path), body);
  }
});
