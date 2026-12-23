// Checks the faked server without a browser: node --test demo/

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import vm from "node:vm";

import relay from "./assistant/worker.mjs";
import { pretendCloudflare, pretendModel } from "./assistant/stand_in.mjs";

const read = (file) => readFile(join(import.meta.dirname, file), "utf8");
const LAMP = "light.living_room_lamp";

const RELAY = "https://relay.example/";

/** A page with the fake in it. `passed` is what reached the real network. With `cloudflare`, the
    demo was built with an assistant. */
async function page(path = "/floorplan", cloudflare = null) {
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
    fetch: async (input, init) => {
      passed.push(input);
      if (input === RELAY) {
        const headers = { ...init.headers, origin: "https://try.example", "cf-connecting-ip": "192.0.2.1" };
        return relay.fetch(new Request(input, { ...init, headers }), cloudflare);
      }
      return new Response(snapshot);
    },
  };
  // Time passes only when a test says so.
  let now = Date.now();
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
    location: { href: `https://try.example${path}`, host: "try.example", pathname: path },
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
    AbortController, ReadableStream, TextDecoder, TextEncoder,
  };
  const scripts = await Promise.all(["history.js", "chat.js", "fake.js"].map(read));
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

test("the page starts signed in, with a home recorded just now", async () => {
  const { window } = await page();
  const session = await (await window.fetch("/api/session")).json();
  assert.equal(session.owner, true);
  assert.equal(session.setup.owner, true);
  const home = await (await window.fetch("/api/home")).json();
  const newest = Math.max(...home.states.map((state) => Date.parse(state.last_reported)));
  assert.ok(Math.abs(Date.now() - newest) < 60_000);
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
  assert.deepEqual([cool.hvac_mode, cool.target_temperature], ["cool", 21]);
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

test("the dashboard is there to look at, and not to change", async () => {
  const { window } = await page();
  const list = await (await window.fetch("/api/dashboards")).json();
  assert.deepEqual(list.map(({ id, src, saved }) => [id, src, saved]), [
    ["at_a_glance", "/boards/at_a_glance/", true],
  ]);
  const { files } = await (await window.fetch("/api/dashboards/at_a_glance")).json();
  const example = join(import.meta.dirname, "../examples/dashboards/at_a_glance/app.js");
  assert.equal(files["app.js"], await readFile(example, "utf8"));
  for (const [method, path] of [
    ["POST", "/api/dashboards"],
    ["PUT", "/api/dashboards/at_a_glance"],
    ["DELETE", "/api/dashboards/at_a_glance"],
    ["GET", "/api/dashboards/at_a_glance/draft"],
  ]) {
    assert.equal((await window.fetch(path, { method })).status, 403, `${method} ${path}`);
  }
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
    ["GET", "/api/assistant"],
    ["PUT", "/api/assistant"],
    ["POST", "/api/assistant/turns"],
    ["POST", "/api/assistant/install"],
    ["POST", "/api/assistant/claude/check"],
    ["POST", "/api/assistant/claude/install"],
  ]) {
    assert.equal((await window.fetch(path, { method })).status, 403, `${method} ${path}`);
  }
  const chat = await window.fetch("/api/assistant/transcript/dashboard%3Aat_a_glance");
  assert.match((await chat.json()).error, /switched off in this demo/);
  assert.deepEqual(await follow(window, "/api/terminal/ws").next(), { closed: 1006 });
  assert.deepEqual(passed, ["/demo/snapshot.json"]);
});

/** What a chat says to a question, and what is kept of it. */
async function converse(window, scope, message) {
  const response = await window.fetch("/api/assistant/turns", {
    method: "POST",
    body: JSON.stringify({ scope, message }),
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
  const { turns } = await (await window.fetch("/api/assistant/transcript/general")).json();
  assert.match(turns[0].body, /sent to a model hosted by Cloudflare/);
  assert.deepEqual(passed, ["/demo/snapshot.json"]);

  await tell(LAMP, "turn_off");
  const first = await converse(window, "general", "Is the living room lamp on?");
  assert.match(first.answer, /Living room lamp: off/);
  assert.deepEqual(first.events.at(-1), { done: true });
  assert.equal(first.turns.length, 3);
  assert.equal(passed.length, 2);
  const [{ content }] = asked[0].input.messages;
  assert.match(content, /Outside temperature|Garden/);
  assert.match(content, /Foyer door lock: (un)?locked \(since \d\d:\d\d\)/);
  assert.doesNotMatch(content, /undefined|null|NaN|\[object/);

  await converse(window, "general", "And the kitchen?");
  const roles = asked[1].input.messages.map(({ role }) => role);
  assert.deepEqual(roles, ["system", "user", "assistant", "user"]);
  assert.doesNotMatch(JSON.stringify(asked[1].input.messages.slice(1)), /hosted by Cloudflare/);

  await window.fetch("/api/assistant/transcript/general", { method: "DELETE" });
  assert.equal((await (await window.fetch("/api/assistant/transcript/general")).json()).turns.length, 1);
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
  // The relay takes 12,000 characters of the home, and what is over that is cut off.
  for (const [at, scope] of pages.entries()) {
    const [, home] = homes[at].split(/The visitor is looking at: .*\n\n/);
    assert.ok(home.length < 11_500, `${scope}: ${home.length} characters`);
  }
  assert.match(homes[2], /In your own Irori I would/);
  assert.match(homes[3], /which\nhelper to choose/);
  assert.match(homes[4], /Installed extensions, all running: Demo \d/);
  assert.ok(homes.some((home) => /last 24 hours: lowest/.test(home)));
  const lock = homes.find((home) => home.includes("Foyer door lock, in Foyer:"));
  assert.match(lock, /\* at \d\d:\d\d it became locked, for \d+ min until now\n {2}\* at \d\d:\d\d it became unlocked, for \d+ min\n/);
  assert.ok(homes.every((home) => !/undefined|null|NaN|\[object/.test(home)));
});

test("without the model, the assistant says so and tells the home itself", async () => {
  const { env } = pretendCloudflare({ VISITOR_LIMIT: "1" });
  const { window } = await page("/floorplan", env);
  await converse(window, "general", "Is a light on?");
  const { answer, turns } = await converse(window, "general", "Is a light on?");
  assert.match(answer, /You have used your questions for today\..*\n\n- Lights on: \*\*/);
  assert.equal(turns.length, 5);
});

test("every chat says what can be asked in it", async () => {
  const { env } = pretendCloudflare({ AI: pretendModel() });
  const { window } = await page("/floorplan", env);
  for (const scope of ["general", "floorplan:ground", "dashboard:at_a_glance", "helpers", "settings", `device:${(await (await window.fetch("/api/home")).json()).devices[0].id}`]) {
    const { turns } = await (await window.fetch(`/api/assistant/transcript/${encodeURIComponent(scope)}`)).json();
    assert.match(turns[0].body, /^(Ask about|Describe) .*\n\nYour question and the state/, scope);
  }
  const refused = await window.fetch("/api/dashboards", { method: "POST" });
  assert.equal(refused.status, 403);
  assert.match((await refused.json()).error, /one sample dashboard/);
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
  const { answer } = await converse(window, "new-automation", "Turn it on at sunset");
  assert.match(answer, /cannot answer here/);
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
  // Automations is an engine: it has no devices.
  assert.deepEqual(
    catalog.filter((entry) => !entry.installed).map((entry) => entry.id),
    ["automations"],
  );
  for (const { id, state } of catalog.filter((entry) => entry.installed)) {
    assert.equal(state, "running", id);
    assert.ok(devices.some((device) => device.protocol === id), id);
    const log = await window.fetch(`/api/extensions/${id}/log`);
    assert.deepEqual(await log.json(), { lines: [] });
  }
  assert.equal((await window.fetch("/api/extensions/automations/log")).status, 403);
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
