// Checks the faked server without a browser: node --test demo/

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import vm from "node:vm";

const read = (file) => readFile(join(import.meta.dirname, file), "utf8");
const LAMP = "light.living_room_lamp";

/** A page with the fake in it. `passed` is what reached the real network. */
async function page(path = "/floorplan") {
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
    fetch: async (input) => {
      passed.push(input);
      return new Response(snapshot);
    },
  };
  const context = {
    window,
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
    URL, Response, Event, EventTarget, MessageEvent, crypto, setTimeout,
  };
  vm.runInNewContext(await read("fake.js"), context);
  const command = (body) =>
    window.fetch("/api/command", { method: "POST", body: JSON.stringify(body) });
  return { window, passed, replaced, command };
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

test("a switch switches, and a lock isn't in the demo yet", async () => {
  const { command } = await page();
  const id = "switch.fridge_plug";
  const off = await (await command({ entity_id: id, command: "turn_off" })).json();
  assert.equal(off.state.on, false);
  assert.equal((await command({ entity_id: "lock.foyer_door_lock", command: "unlock" })).status, 403);
});

test("the extensions are listed, and only the Demo one is installed", async () => {
  const { window } = await page();
  const catalog = await (await window.fetch("/api/catalog")).json();
  assert.ok(catalog.length > 10);
  assert.deepEqual(
    catalog.filter((entry) => entry.installed).map((entry) => [entry.id, entry.state]),
    [["demo", "running"]],
  );
  assert.ok(catalog.every((entry) => entry.official && entry.icon && !entry.busy));
  assert.deepEqual(await (await window.fetch("/api/extensions/demo/log")).json(), { lines: [] });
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
