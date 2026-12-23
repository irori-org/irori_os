// "Try Irori": the server, faked inside the browser.
//
// The page in this folder's build is Irori's real web UI. This script runs before it and
// replaces the two ways it reaches a server: `fetch`, and `WebSocket`. Answers come from
// `snapshot.json`, recorded from a real Irori with the Demo extension and pretend devices for the
// others. Commands change a copy of it in memory, so reloading the page starts over. Nothing under
// `/api/` leaves the browser, except a question to the assistant in a demo built with one
// (`chat.js`).
//
// Whatever isn't listed in `answer` is refused, so an address added to Irori later is refused
// here until somebody adds it.
//
// An `<img>` or an `<iframe>` doesn't go through `fetch`. What the page loads that way (an
// extension's icon, a dashboard) are files in the build, at the address the server has them.
(() => {
  "use strict";

  const SNAPSHOT_URL = "/demo/snapshot.json";
  const REFUSED = "This is not available in the demo.";
  /** Said in every chat of a demo built without a relay. */
  const NO_ASSISTANT =
    "The assistant is switched off in this demo. In your own Irori, it draws and changes dashboards from a description, and answers questions about your home.";
  const NO_NEW_DASHBOARD =
    "The demo has one sample dashboard. In your own Irori, you describe a screen here and the assistant draws it.";

  const realFetch = window.fetch.bind(window);
  const RealWebSocket = window.WebSocket;
  const started = Date.now();
  const sockets = new Set();
  /** What each entity's state was when the page opened, and each change since. */
  const changes = new Map();

  // --- The home ---------------------------------------------------------------------------

  /** The snapshot, with its times moved so that it was recorded just now. Read once. */
  let loading;
  function load() {
    loading ??= realFetch(SNAPSHOT_URL, { cache: "no-cache" }).then(async (response) => {
      if (!response.ok) throw new Error(`${SNAPSHOT_URL} returned ${response.status}`);
      const snapshot = await response.json();
      const by = started - Date.parse(snapshot.recorded_at);
      for (const state of snapshot.home.states) {
        for (const key of ["last_changed", "last_updated", "last_reported"]) {
          state[key] = new Date(Math.min(started, Date.parse(state[key]) + by)).toISOString();
        }
      }
      snapshot.home.states = snapshot.home.states.map((state) => {
        const opened = demoHistory.opening(entityOf(snapshot.home, state.entity_id), state, started);
        changes.set(state.entity_id, [opened]);
        return opened;
      });
      return snapshot;
    });
    return loading;
  }

  /** A context id: a ULID, 48 bits of time and 80 of chance in Crockford's base 32. */
  function contextId() {
    const digits = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let time = Date.now();
    let id = "";
    for (let i = 0; i < 10; i += 1) {
      id = digits[time % 32] + id;
      time = Math.floor(time / 32);
    }
    for (const byte of crypto.getRandomValues(new Uint8Array(16))) id += digits[byte % 32];
    return id;
  }

  // --- Commands ---------------------------------------------------------------------------

  /** A light's value after `command`, or null when it isn't one a light takes. The same rules
      as the Demo extension's lights (`extensions/demo/src/gadgets/light.rs`). */
  function light(value, capabilities, command, data) {
    if (command === "turn_off") return { ...value, on: false };
    if (command !== "turn_on") return null;
    const next = { ...value, on: true };
    if (capabilities.brightness && data.brightness != null) next.brightness = data.brightness;
    // A lamp shows a white or a color: taking one puts the other away.
    if (capabilities.color_temp_kelvin && data.color_temp_kelvin != null) {
      next.color_temp_kelvin = data.color_temp_kelvin;
      next.color_mode = "color_temp";
      delete next.rgb;
    }
    if (capabilities.rgb && data.rgb != null) {
      next.rgb = data.rgb;
      next.color_mode = "rgb";
      delete next.color_temp_kelvin;
    }
    return next;
  }

  function onOff(value, capabilities, command) {
    if (command !== "turn_on" && command !== "turn_off") return null;
    return { ...value, on: command === "turn_on" };
  }

  /** `gadgets/lock.rs`. It locks itself again later: see `carryOn`. */
  function lock(value, capabilities, command) {
    if (command === "lock") return { ...value, state: "locked" };
    if (command === "unlock") return { ...value, state: "unlocked" };
    if (command === "open" && capabilities.open) return { ...value, state: "open" };
    return null;
  }

  /** `gadgets/garage_door.rs`. A command says where to go, and `carryOn` moves the door. */
  function cover(value, capabilities, command, data, memory) {
    if (command === "open") memory.target = 100;
    else if (command === "close") memory.target = 0;
    else if (command === "stop") memory.target = value.position;
    else if (command === "set_position") memory.target = data.position;
    else return null;
    return doorAt(value, value.position, memory.target);
  }

  function doorAt(value, position, target) {
    let state = position === 0 ? "closed" : "open";
    if (target > position) state = "opening";
    if (target < position) state = "closing";
    return { ...value, state, position };
  }

  /** `gadgets/tv.rs`. */
  function mediaPlayer(value, capabilities, command, data, memory) {
    const { title, position, ...untitled } = value;
    if (title) memory.title = title;
    const speaker = capabilities.device_class === "speaker";
    const usual = memory.title ?? (speaker ? "Morning jazz" : "The evening news");
    const next = { ...untitled, state: "playing" };
    switch (command) {
      case "turn_on":
      case "media_stop":
        return { ...untitled, state: "idle" };
      case "turn_off":
        return { ...untitled, state: "off" };
      case "volume_set":
        return { ...value, volume: data.volume };
      case "volume_mute":
        return { ...value, muted: data.mute };
      case "media_play":
        return { ...value, state: "playing", title: usual };
      case "media_pause":
        return { ...value, state: "paused" };
      case "media_play_pause":
        return value.state === "playing"
          ? { ...value, state: "paused" }
          : { ...value, state: "playing", title: usual };
      case "media_next_track":
        return { ...next, title: speaker ? "The next song" : "The next show" };
      case "media_previous_track":
        return { ...next, title: speaker ? "The previous song" : "The previous show" };
      default:
        return null;
    }
  }

  /** `gadgets/thermostat.rs`. */
  function climate(value, capabilities, command, data, memory) {
    const next = { ...value };
    switch (command) {
      case "turn_on":
        next.hvac_mode = memory.onMode ?? "heat";
        break;
      case "turn_off":
        next.hvac_mode = "off";
        break;
      case "set_hvac_mode":
        next.hvac_mode = data.hvac_mode;
        break;
      case "set_temperature":
        next.hvac_mode = data.hvac_mode ?? value.hvac_mode;
        if (data.temperature != null) {
          next.target_temperature = data.temperature;
          // A target set by hand is no preset's.
          delete next.preset_mode;
        }
        break;
      case "set_preset_mode":
        next.preset_mode = data.preset_mode;
        next.target_temperature = { comfort: 21, eco: 18.5 }[data.preset_mode] ?? 15;
        break;
      default:
        return null;
    }
    if (next.hvac_mode !== "off") memory.onMode = next.hvac_mode;
    // Not every thermostat says what it is doing.
    if (value.hvac_action == null) return next;
    if (next.hvac_mode === "off") {
      next.hvac_action = "off";
    } else {
      const cold = next.current_temperature < next.target_temperature;
      next.hvac_action = cold ? "heating" : "idle";
    }
    return next;
  }

  function number(value, capabilities, command, data) {
    return command === "set_value" ? { ...value, value: data.value } : null;
  }

  function select(value, capabilities, command, data) {
    if (command !== "select_option" || !capabilities.options.includes(data.option)) return null;
    return { ...value, option: data.option };
  }

  /** `gadgets/boiler.rs`. The water warms up afterwards: see `carryOn`. */
  function waterHeater(value, capabilities, command, data, memory) {
    if (value.operation_mode !== "off") memory.onMode = value.operation_mode;
    switch (command) {
      case "turn_on":
        return { ...value, operation_mode: memory.onMode ?? capabilities.operation_modes[0] };
      case "turn_off":
        return { ...value, operation_mode: "off" };
      case "set_operation_mode":
        return { ...value, operation_mode: data.operation_mode };
      case "set_temperature":
        return {
          ...value,
          operation_mode: data.operation_mode ?? value.operation_mode,
          target_temperature: data.temperature,
        };
      default:
        return null;
    }
  }

  function vacuum(value, capabilities, command, data) {
    const doing = { start: "cleaning", pause: "paused", stop: "idle", return_to_base: "returning" };
    if (command === "set_fan_speed") return { ...value, fan_speed: data.fan_speed };
    if (command === "return_to_base" && value.activity === "docked") return value;
    return command in doing ? { ...value, activity: doing[command] } : null;
  }

  /** How each kind of entity answers a command: with its value after it, or with null for a
      command the demo doesn't have. The rules are the Demo extension's (`extensions/demo/src/`),
      for the other extensions' devices too.
      `memory` is the entity's own, for what its value doesn't say. */
  const KINDS = new Map([
    ["light", light],
    ["switch", onOff],
    ["lock", lock],
    ["cover", cover],
    ["media_player", mediaPlayer],
    ["climate", climate],
    ["number", number],
    ["select", select],
    ["water_heater", waterHeater],
    ["vacuum", vacuum],
  ]);
  const memories = new Map();
  function memoryOf(id) {
    if (!memories.has(id)) memories.set(id, {});
    return memories.get(id);
  }

  /** What the page lets somebody type but a server refuses: a target the thermostat can't
      have. Null when there is nothing wrong. */
  function outOfRange({ min_temp: min, max_temp: max }, command, { temperature }) {
    if (command !== "set_temperature" || temperature == null) return null;
    if (temperature >= min && temperature <= max) return null;
    return `temperature ${temperature} is out of range; it must be from ${min} to ${max}`;
  }

  // A door, curtain or awning moves this far, in percent, this often, in milliseconds.
  const DOOR_STEP = 50;
  const DOOR_EVERY = 2000;
  // The setting for how many seconds the lock stays unlocked; 0 is for good.
  const LOCK = "lock.foyer_door_lock";
  const LOCK_AGAIN_AFTER = "number.foyer_door_lock_lock_again_after";

  // How often heated water gains a degree, how long a vacuum takes to get back to its dock, and
  // how long a button's work takes, in milliseconds.
  const WARM_EVERY = 5000;
  const DOCK_AFTER = 8000;
  const WORK_FOR = 8000;

  const stateOf = (home, id) => home.states.find((state) => state.entity_id === id);
  const entityOf = (home, id) => home.entities.find((entity) => entity.id === id);

  /** A change the device made, not a person. */
  function itself(home, id, value) {
    put(home, id, value, { type: "device", protocol: entityOf(home, id).protocol });
  }

  /** What a device goes on to do by itself after a command. */
  function carryOn(home, id, command) {
    const { state: value } = stateOf(home, id);
    if (value.kind === "cover") moveDoor(home, id);
    if (value.kind === "water_heater") warm(home, id);
    if (value.kind === "vacuum") dock(home, id);
    if (value.kind === "switch") meter(home, id, value.on);
    if (id === LOCK) {
      const memory = memoryOf(LOCK);
      if (command === "unlock") memory.unlockedAt = Date.now();
      lockLater(home);
    }
    if (id === LOCK_AGAIN_AFTER) lockLater(home);
  }

  function moveDoor(home, id) {
    const memory = memoryOf(id);
    const { position } = stateOf(home, id).state;
    if (memory.timer || memory.target === position) return;
    memory.timer = setTimeout(() => {
      memory.timer = null;
      // Told something else meanwhile, it goes there instead.
      const { state: value } = stateOf(home, id);
      const by = Math.max(-DOOR_STEP, Math.min(DOOR_STEP, memory.target - value.position));
      if (by === 0) return;
      const to = value.position + by;
      itself(home, id, doorAt(value, to, memory.target));
      moveDoor(home, id);
    }, DOOR_EVERY);
  }

  function lockLater(home) {
    const memory = memoryOf(LOCK);
    clearTimeout(memory.timer);
    const after = stateOf(home, LOCK_AGAIN_AFTER).state.value * 1000;
    const { state: value } = stateOf(home, LOCK);
    if (value.state !== "unlocked" || after === 0) return;
    const since = Date.now() - (memory.unlockedAt ?? started);
    memory.timer = setTimeout(() => {
      itself(home, LOCK, { ...value, state: "locked" });
    }, Math.max(0, after - since));
  }

  /** An outlet that is off powers nothing: what it measures drops to 0, and comes back. */
  function meter(home, id, on) {
    const outlet = entityOf(home, id);
    if (outlet.capabilities.device_class !== "outlet") return;
    for (const { id: sensor, device_id, capabilities } of home.entities) {
      const measured = ["power", "current"].includes(capabilities.device_class);
      if (device_id !== outlet.device_id || !measured) continue;
      const { state: reading } = stateOf(home, sensor);
      const memory = memoryOf(sensor);
      memory.used = reading.value || memory.used;
      itself(home, sensor, { ...reading, value: on ? memory.used ?? 0 : 0 });
    }
  }

  function warm(home, id) {
    const memory = memoryOf(id);
    if (memory.timer) return;
    memory.timer = setTimeout(() => {
      memory.timer = null;
      const { state: value } = stateOf(home, id);
      const { current_temperature: now, target_temperature: target } = value;
      if (["off", "manual_no_heating"].includes(value.operation_mode) || now >= target) return;
      itself(home, id, { ...value, current_temperature: Math.min(target, now + 1) });
      warm(home, id);
    }, WARM_EVERY);
  }

  function dock(home, id) {
    const memory = memoryOf(id);
    clearTimeout(memory.timer);
    if (stateOf(home, id).state.activity !== "returning") return;
    memory.timer = setTimeout(() => {
      itself(home, id, { ...stateOf(home, id).state, activity: "docked" });
    }, DOCK_AFTER);
  }

  const LITTER = "sensor.petkit_20001_status";
  const FED = "sensor.petkit_10001_fed_today";
  const FEED_AMOUNT = "number.petkit_10001_feed_amount";
  const SMOKE = "binary_sensor.smoke_detector_smoke";

  /** What each button does. A button has no value of its own: it shows in another entity's. */
  const BUTTONS = new Map([
    ["button.smoke_detector_test", (home) => {
      const smoke = (on) => itself(home, SMOKE, { ...stateOf(home, SMOKE).state, on });
      smoke(true);
      const memory = memoryOf(SMOKE);
      clearTimeout(memory.timer);
      memory.timer = setTimeout(() => smoke(false), WORK_FOR);
    }],
    ["button.petkit_10001_serve", (home) => {
      const { state: fed } = stateOf(home, FED);
      itself(home, FED, { ...fed, value: fed.value + stateOf(home, FEED_AMOUNT).state.value });
    }],
    ["button.petkit_20001_clean", (home) => litter(home, "cleaning")],
    ["button.petkit_20001_dump_litter", (home) => litter(home, "dumping")],
    ["button.petkit_20001_level_litter", (home) => litter(home, "levelling")],
    ["button.petkit_20001_pause", (home) => {
      if (stateOf(home, LITTER).state.value !== "idle") litter(home, "paused");
    }],
    ["button.petkit_20001_resume", (home) => {
      if (stateOf(home, LITTER).state.value === "paused") litter(home, memoryOf(LITTER).work);
    }],
    ["button.petkit_20001_stop", (home) => litter(home, "idle")],
  ]);

  /** The litter box works for a while, then is idle again. Paused, it waits. */
  function litter(home, status) {
    const memory = memoryOf(LITTER);
    clearTimeout(memory.timer);
    const say = (value) => itself(home, LITTER, { ...stateOf(home, LITTER).state, value });
    say(status);
    if (status === "idle" || status === "paused") return;
    memory.work = status;
    memory.timer = setTimeout(() => say("idle"), WORK_FOR);
  }

  /** Gives an entity a new value and tells every open socket. `origin` is who changed it. */
  function put(home, id, value, origin) {
    const at = home.states.findIndex((state) => state.entity_id === id);
    const before = home.states[at];
    // The page drops a state that isn't newer than the one it shows.
    const now = Math.max(Date.now(), Date.parse(before.last_updated) + 1);
    const stamp = new Date(now).toISOString();
    const changed = JSON.stringify(value) !== JSON.stringify(before.state);
    const state = {
      ...before,
      state: value,
      last_changed: changed ? stamp : before.last_changed,
      last_updated: stamp,
      last_reported: stamp,
      context: { id: contextId(), origin },
    };
    home.states[at] = state;
    if (changed) changes.get(id).push(state);
    for (const socket of sockets) socket.say({ type: "state", entity_id: id, state });
    return state;
  }

  /** Carries out a command and answers with the new state. */
  function carryOut({ home, session }, { entity_id: id, command, data }) {
    const entity = entityOf(home, id);
    const before = stateOf(home, id);
    if (!entity || !before) return refuse(404, `There is no entity \`${id}\`.`);
    const { capabilities } = entity;
    const wrong = outOfRange(capabilities, command, data ?? {});
    if (wrong) return refuse(400, wrong);
    const by = { type: "user", user_id: session.user.id };
    const pressed = command === "press" && BUTTONS.get(id);
    if (pressed) {
      const state = put(home, id, before.state, by);
      pressed(home);
      return json(state);
    }
    // Irori turns this into one of the other two, from the value it has now.
    const flip = command === "toggle" && typeof before.state?.on === "boolean";
    const told = flip ? (before.state.on ? "turn_off" : "turn_on") : command;
    const answers = KINDS.get(before.state?.kind);
    const value = answers?.(before.state, capabilities, told, data ?? {}, memoryOf(id));
    if (!value) return refuse(403, REFUSED);
    const state = put(home, id, value, by);
    carryOn(home, id, told);
    return json(state);
  }

  // --- HTTP -------------------------------------------------------------------------------

  function json(body, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json" },
    });
  }

  function refuse(status, error) {
    return json({ error }, status);
  }

  /** The assistant, in a demo that was built with a relay's address (`xtask/src/demo.rs`). */
  const chat = demoRelay ? demoChat(demoRelay, realFetch) : null;

  /** The changes of an entity's last day, oldest first. */
  function dayOf(home, id) {
    const [opened, ...since] = changes.get(id);
    return [...demoHistory.day(entityOf(home, id), opened, started), ...since];
  }

  /** An entity's last day, or with `/summary` its hours since a time. The past is made up; what
      happened since the page opened is what happened. */
  function lastDay({ home }, id, summary, search) {
    const entity = entityOf(home, id);
    if (!entity || !changes.has(id)) return refuse(404, `there is no entity \`${id}\``);
    if (!summary) return json({ entity: id, states: dayOf(home, id) });
    const from = Date.parse(search.get("since"));
    if (Number.isNaN(from)) return refuse(422, "say how far back, as since=2026-01-01T00:00:00Z");
    return json({ entity: id, points: demoHistory.hours(entity, changes.get(id)[0], from, started) });
  }

  async function answer(request, { pathname: path, searchParams }) {
    const snapshot = await load();
    const past = request.method === "GET" && /^\/api\/history\/([a-z0-9_.]+?)(\/summary)?$/.exec(path);
    if (past) return lastDay(snapshot, past[1], past[2], searchParams);
    if (!chat && /^\/api\/assistant\/(transcript|turns)\b/.test(path)) return refuse(403, NO_ASSISTANT);
    if (chat && path.startsWith("/api/assistant")) {
      const { home } = snapshot;
      const said = await chat(request, path, snapshot, (id) => dayOf(home, id));
      return said ?? refuse(403, REFUSED);
    }
    // The page reads the log of what's installed, to mark an extension that has trouble.
    const log = request.method === "GET" && /^\/api\/extensions\/([a-z]+)\/log$/.exec(path);
    if (log && snapshot.catalog.some((entry) => entry.id === log[1] && entry.installed)) {
      return json({ lines: [] });
    }
    if (request.method === "GET" && Object.hasOwn(snapshot.dashboards, path)) {
      return json(snapshot.dashboards[path]);
    }
    // For a dashboard, which asks for a camera's picture with `fetch`.
    if (request.method === "GET" && Object.hasOwn(snapshot.pictures, path)) {
      return new Response(snapshot.pictures[path], { headers: { "content-type": "image/svg+xml" } });
    }
    switch (`${request.method} ${path}`) {
      case "GET /api/session":
        return json(snapshot.session);
      case "GET /api/home":
        return json(snapshot.home);
      case "GET /api/health":
        return json({ ...snapshot.health, uptime_ms: Date.now() - started });
      case "GET /api/apps":
        return json(snapshot.apps);
      case "GET /api/catalog":
        return json(snapshot.catalog);
      case "POST /api/dashboards":
        return refuse(403, NO_NEW_DASHBOARD);
      case "POST /api/command":
        return carryOut(snapshot, await request.json());
      default:
        return refuse(403, REFUSED);
    }
  }

  function ours(url) {
    return url.host === location.host && url.pathname.startsWith("/api/");
  }

  window.fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : input, location.href);
    if (!ours(url)) return realFetch(input, init);
    return answer(new Request(input, init), url);
  };

  // --- The live socket --------------------------------------------------------------------

  /** Enough of a WebSocket for the page: it opens, says the whole home, then each change. */
  class LiveSocket extends EventTarget {
    constructor(url) {
      super();
      this.url = url.href;
      this.protocol = "";
      this.extensions = "";
      this.binaryType = "blob";
      this.bufferedAmount = 0;
      this.readyState = RealWebSocket.CONNECTING;
      for (const type of ["open", "message", "error", "close"]) {
        this[`on${type}`] = null;
        this.addEventListener(type, (event) => this[`on${type}`]?.(event));
      }
      this.open(url.pathname).catch(() => this.fail());
    }

    async open(path) {
      if (path !== "/api/ws") throw new Error(REFUSED);
      const { home } = await load();
      if (this.readyState !== RealWebSocket.CONNECTING) return;
      this.readyState = RealWebSocket.OPEN;
      this.dispatchEvent(new Event("open"));
      sockets.add(this);
      this.say({ type: "snapshot", home });
    }

    say(message) {
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(message) }));
    }

    /** The page sends nothing on the live socket. */
    send() {}

    fail() {
      if (this.readyState === RealWebSocket.CLOSED) return;
      this.dispatchEvent(new Event("error"));
      this.end(1006, false);
    }

    close(code = 1000) {
      // Answered later, as a browser does.
      if (this.readyState >= RealWebSocket.CLOSING) return;
      this.readyState = RealWebSocket.CLOSING;
      sockets.delete(this);
      setTimeout(() => this.end(code, true));
    }

    end(code, wasClean) {
      this.readyState = RealWebSocket.CLOSED;
      sockets.delete(this);
      this.dispatchEvent(new CloseEvent("close", { code, wasClean }));
    }
  }

  window.WebSocket = new Proxy(RealWebSocket, {
    construct(target, args) {
      const url = new URL(args[0], location.href);
      return ours(url) ? new LiveSocket(url) : Reflect.construct(target, args);
    },
  });

  // A bare address opens the settings in Irori. A visitor should see the home first.
  if (location.pathname === "/") history.replaceState(null, "", "/floorplan");

  // --- The banner -------------------------------------------------------------------------

  /** Outside the page's own elements, so the UI itself is the one Irori ships. */
  function banner() {
    const style = document.createElement("style");
    style.textContent = `
      .demo-banner { position: fixed; z-index: 1100; right: .75rem; bottom: .75rem;
        padding: .35rem .8rem; border-radius: 2rem; white-space: nowrap;
        background: var(--ink); color: var(--paper); font: .8rem var(--sans);
        box-shadow: 0 2px 10px rgb(0 0 0 / .25); }
      /* It would cover the button that sends a question. */
      body:has(.studio.docked) .demo-banner { display: none; }
      /* On a phone it would stay on top of something: it says so, and goes. */
      @media (max-width: 40rem) {
        .demo-banner { animation: demo-banner 0s 6s forwards; }
        @keyframes demo-banner { to { visibility: hidden; } }
      }
      @media (prefers-color-scheme: dark) {
        .demo-banner { box-shadow: 0 0 0 1px var(--line), 0 2px 10px rgb(0 0 0 / .5); }
      }`;
    const strip = document.createElement("div");
    strip.className = "demo-banner";
    strip.setAttribute("role", "note");
    strip.append("Demo home");
    strip.title = "Simulated devices. Changes are lost when you reload the page.";
    document.head.append(style);
    document.body.append(strip);
  }
  document.addEventListener("DOMContentLoaded", banner);
})();
