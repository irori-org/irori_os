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
  const RULES_URL = "/demo/rules.wasm";
  const GUIDE_URL = "/demo/guide.md";
  const ENGINE_URL = "/demo/automations.wasm";
  const REFUSED = "This is not available in the demo.";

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
      for (const row of snapshot.activity) row.at = new Date(Date.parse(row.at) + by).toISOString();
      for (const network of snapshot.network.networks) {
        if (network.scanned_at) network.scanned_at = new Date(Math.min(started, Date.parse(network.scanned_at) + by)).toISOString();
      }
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
      Object.assign(snapshot, demoParts(snapshot));
      return snapshot;
    }).catch((error) => {
      // The next request tries again.
      loading = undefined;
      throw error;
    });
    return loading;
  }

  /** The parts of the server that keep something of their own, over this home. */
  function demoParts(snapshot) {
    const { home } = snapshot;
    const homeAssistant = demoHomeAssistant(() => home);
    const automations = demoEngine(async () => {
      const response = await realFetch(ENGINE_URL);
      if (!response.ok) throw new Error(`${ENGINE_URL} returned ${response.status}`);
      return { program: await response.arrayBuffer(), flows: snapshot.flows };
    }, {
      registry: () => ({
        entities: home.entities,
        timezone: !!snapshot.place.time_zone,
        location: !!snapshot.place.location,
        place: {
          time_zone: snapshot.place.time_zone,
          latitude: snapshot.place.location?.latitude,
          longitude: snapshot.place.location?.longitude,
        },
      }),
      states: () => home.states,
      dayOf: (id) => dayOf(home, id),
      reach: (id) => {
        const user = [snapshot.session.user, ...snapshot.users].find((one) => one.id === id);
        return { here: !!user, name: user?.name ?? "", owner: user?.role === "owner" };
      },
      call(asked, origin, parent, flow) {
        if (flow) flowOf.set(origin.run_id, flow);
        const { state, code, error } = perform(snapshot, asked, origin, parent);
        if (!state) throw new Error(`${code}: ${error}`);
        return null;
      },
      askExtension(extension, method, params) {
        if (extension !== "homeassistant") throw new Error(`\`${extension}\` does not answer other extensions`);
        return homeAssistant(method, params);
      },
    });
    tellEngine = automations;
    const changed = () => {
      for (const socket of sockets) socket.say({ type: "changed" });
      automations.homeChanged();
    };
    const helpers = demoHelpers(async () => {
      const response = await realFetch(RULES_URL);
      if (!response.ok) throw new Error(`${RULES_URL} returned ${response.status}`);
      return response.arrayBuffer();
    }, {
      home: () => home,
      there: snapshot.helpers,
      dayOf: (id) => dayOf(home, id),
      changed,
      timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      itself: (id, value, attributes, again) => put(home, id, value, { type: "device", protocol: "helpers" }, attributes, again),
      add(entity, value, attributes) {
        const at = new Date().toISOString();
        const state = {
          entity_id: entity.id,
          availability: "available",
          state: value ?? null,
          attributes,
          last_changed: at,
          last_updated: at,
          last_reported: at,
          context: { id: contextId(), origin: { type: "device", protocol: "helpers" } },
        };
        home.entities.push(entity);
        home.states.push(state);
        changes.set(entity.id, [state]);
      },
      remove(id) {
        home.entities = home.entities.filter((entity) => entity.id !== id);
        home.states = home.states.filter((state) => state.entity_id !== id);
        changes.delete(id);
      },
    });
    heard = helpers.heard;
    const boards = demoBoards(snapshot.dashboards, {
      origin: location.origin,
      address: (page) => URL.createObjectURL(new Blob([page], { type: "text/html" })),
      user: snapshot.session.user.name,
      // Its chat goes with it, as in Irori.
      deleted: (id) => chat.forget(`dashboard:${id}`),
    });
    const rooms = demoRooms(home, helpers, changed);
    const chat = demoChat(demoRelay, realFetch, {
      automations,
      dayOf: (id) => dayOf(home, id),
      boards,
      helpers,
      rooms,
      guide: async () => {
        const response = await realFetch(GUIDE_URL);
        if (!response.ok) throw new Error(`${GUIDE_URL} returned ${response.status}`);
        return response.text();
      },
    });
    return { helpers, boards, rooms, chat, automations };
  }

  /** What tells the helpers that an entity changed. */
  let heard = () => {};
  /** The Automations extension, once the home is there. */
  let tellEngine = null;

  /** The rooms, the floors and the plan (`crates/irori/src/server.rs`). */
  function demoRooms(home, helpers, changed) {
    const said = (body, status = 200) => ({ body, status });
    const refused = (error) => ({ body: { error }, status: 400 });
    const lists = { areas: home.areas, floors: home.floors };
    const of = (list, id) => lists[list].find((one) => one.id === id);
    const add = (list, word, thing) => {
      const id = helpers.free(helpers.slug(thing.name, word), (taken) => of(list, taken));
      const made = { id, ...thing };
      lists[list].push(made);
      lists[list].sort((a, b) => (a.id < b.id ? -1 : 1));
      changed();
      return made;
    };
    const area = (name, floor) => add("areas", "area", { name, ...(floor && { floor_id: floor }) });
    const floor = (name, level = 0) => add("floors", "floor", { name, level });

    async function save(plan) {
      const { plan: kept, rooms } = await helpers.ask({ ask: "plan", plan });
      home.floorplan = kept;
      let placed = 0;
      for (const [id, room] of rooms) {
        const device = home.devices.find((one) => one.id === id);
        if (!device || device.area_id === room || !of("areas", room)) continue;
        device.area_id = room;
        placed += 1;
      }
      changed();
      return said({ placed });
    }

    function edit(list, one, { name, level, floor: to }) {
      if (name != null) one.name = name;
      if (level != null) one.level = level;
      if (list === "areas" && to === null) delete one.floor_id;
      else if (list === "areas" && to) one.floor_id = to;
      changed();
      return { body: null, status: 204 };
    }

    function remove(list, one) {
      lists[list].splice(lists[list].indexOf(one), 1);
      const key = list === "areas" ? "area_id" : "floor_id";
      for (const thing of [...home.devices, ...home.entities, ...home.areas]) {
        if (thing[key] === one.id) delete thing[key];
      }
      changed();
      return { body: null, status: 204 };
    }

    return {
      /** Answers a request about them, or null for one there is not. */
      async answer(method, path, body) {
        if (path === "/api/floorplan" && method === "PUT") {
          return save(body).catch((error) => refused(error.message));
        }
        const [, list, id] = /^\/api\/(areas|floors)(?:\/([a-z0-9_]+))?$/.exec(path) ?? [];
        if (!list) return null;
        if (!id) {
          if (method !== "POST") return null;
          if (!body.name?.trim()) return refused("a name must not be empty");
          return said(list === "areas" ? area(body.name.trim(), body.floor) : floor(body.name.trim(), body.level), 201);
        }
        const one = of(list, id);
        if (!one) return refused(`there is no ${list === "areas" ? "room" : "floor"} \`${id}\``);
        if (method === "PATCH") return edit(list, one, body);
        return method === "DELETE" ? remove(list, one) : null;
      },
      /** Adds what the assistant's list adds, and answers what it wants removed, for the person
          to be asked about. */
      arrange(ops, here) {
        if (ops.length > 12) throw new Error("that is more than 12 changes at once");
        // All of it is checked before any of it is done: the model writes a refused list again in
        // full, and what had been added would be there twice.
        const coming = ops.filter(({ op }) => op === "add_floor").map(({ name }) => helpers.slug(String(name), "floor"));
        for (const { op, name, floor: on, area: room } of ops) {
          if (op === "add_floor" || op === "add_area") {
            if (typeof name !== "string" || !name.trim()) throw new Error("a name must not be empty");
            if (op === "add_area" && on != null && !of("floors", on) && !coming.includes(on)) throw new Error(`there is no floor \`${on}\``);
          } else if (op === "remove_area") {
            if (!of("areas", room)) throw new Error(`there is no room \`${room}\``);
          } else if (op === "remove_floor") {
            if (!of("floors", on)) throw new Error(`there is no floor \`${on}\``);
          } else {
            throw new Error(`there is no change called \`${op}\``);
          }
        }
        return ops.flatMap(({ op, name, level, floor: on, area: room }) => {
          if (op === "add_floor") floor(name.trim(), level);
          else if (op === "add_area") area(name.trim(), on ?? here);
          else {
            const [list, kind, id] = op === "remove_area" ? ["areas", "area", room] : ["floors", "floor", on];
            return [{ kind, id, name: of(list, id).name }];
          }
          return [];
        });
      },
    };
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
    // One that can heat and cool at once keeps two temperatures, and aims for both only then.
    const both = capabilities.target_temperature_range;
    if (both) {
      memory.low ??= value.target_temp_low ?? value.target_temperature;
      memory.high ??= value.target_temp_high ?? memory.low + 4;
    }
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
        if (both) {
          const one = next.hvac_mode === "cool" ? "high" : "low";
          memory[one] = data.temperature ?? memory[one];
          memory.low = data.target_temp_low ?? memory.low;
          memory.high = data.target_temp_high ?? memory.high;
          // One set past the other takes it along. Both at once are in order: see `outOfRange`.
          if (memory.low > memory.high) {
            if (data.target_temp_high != null || (data.temperature != null && one === "high")) memory.low = memory.high;
            else memory.high = memory.low;
          }
        } else if (data.temperature != null) {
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
    if (both) {
      for (const target of ["target_temperature", "target_temp_low", "target_temp_high"]) delete next[target];
      if (next.hvac_mode === "heat_cool") Object.assign(next, { target_temp_low: memory.low, target_temp_high: memory.high });
      else next.target_temperature = next.hvac_mode === "cool" ? memory.high : memory.low;
    }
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
  function outOfRange({ min_temp: min, max_temp: max }, command, data) {
    if (command !== "set_temperature") return null;
    const { temperature, target_temp_low: low, target_temp_high: high } = data;
    const wrong = [temperature, low, high].find((one) => one != null && (one < min || one > max));
    if (wrong != null) return `temperature ${wrong} is out of range; it must be from ${min} to ${max}`;
    return low > high ? `target_temp_low ${low} is above target_temp_high ${high}` : null;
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
  // `extensions/demo/src/lib.rs`.
  const SCAN_TAKES = 4000;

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

  /** Gives an entity a new value and tells every open socket. `origin` is who changed it. With
      `again`, the same value counts as a change: a button's event. */
  function put(home, id, value, origin, attributes = null, again = false, parent = null) {
    const at = home.states.findIndex((state) => state.entity_id === id);
    const before = home.states[at];
    // The page drops a state that isn't newer than the one it shows.
    const now = Math.max(Date.now(), Date.parse(before.last_updated) + 1);
    const stamp = new Date(now).toISOString();
    const changed = again || JSON.stringify(value) !== JSON.stringify(before.state);
    const state = {
      ...before,
      state: value,
      ...(attributes && { attributes }),
      last_changed: changed ? stamp : before.last_changed,
      last_updated: stamp,
      last_reported: stamp,
      context: { id: contextId(), ...(parent && { parent_id: parent }), origin },
    };
    home.states[at] = state;
    if (changed) changes.get(id).push(state);
    for (const socket of sockets) socket.say({ type: "state", entity_id: id, state });
    if (changed) heard(id);
    tellEngine?.changed(before, state);
    return state;
  }

  /** Carries out a person's command and answers with the new state. */
  function carryOut(snapshot, asked) {
    const { state, status, error } = perform(snapshot, asked, { type: "user", user_id: snapshot.session.user.id });
    return state ? json(state) : refuse(status, error);
  }

  /** Carries out a command for `by`, as part of what `parent` began. Returns the new state, or what
      is wrong: the status for the page, and the core's word for it (`crates/irori-core/src/engine.rs`)
      for a flow. */
  function perform(snapshot, { entity_id: id, command, data }, by, parent = null) {
    const { home, helpers } = snapshot;
    const entity = entityOf(home, id);
    const before = stateOf(home, id);
    if (!entity || !before) return { status: 404, code: "unknown_entity", error: `There is no entity \`${id}\`.` };
    const { capabilities } = entity;
    const wrong = outOfRange(capabilities, command, data ?? {});
    if (wrong) return { status: 400, code: "failed", error: wrong };
    const set = (value) => put(home, id, value, by, null, false, parent);
    const pressed = command === "press" && BUTTONS.get(id);
    if (pressed) {
      const state = set(before.state);
      pressed(home);
      return { state };
    }
    // Irori turns this into one of the other two, from the value it has now.
    const flip = command === "toggle" && typeof before.state?.on === "boolean";
    const told = flip ? (before.state.on ? "turn_off" : "turn_on") : command;
    let does;
    try {
      does = helpers.told(id, told, data ?? {});
    } catch (error) {
      return { status: 400, code: "failed", error: error.message };
    }
    if (does) {
      for (const [entity_id, name, words] of does.pass ?? []) {
        perform(snapshot, { entity_id, command: name, data: words }, by, parent);
      }
      if (does.value !== undefined) set(does.value);
      does.then?.();
      return { state: stateOf(home, id) };
    }
    const answers = KINDS.get(before.state?.kind);
    const value = answers?.(before.state, capabilities, told, data ?? {}, memoryOf(id));
    if (!value) return { status: 403, code: "not_supported", error: REFUSED };
    const state = set(value);
    carryOn(home, id, told);
    return { state };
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

  /** The changes of an entity's last day, oldest first. */
  function dayOf(home, id) {
    // A flow may name an entity that is gone.
    if (!changes.has(id)) return [];
    const [opened, ...since] = changes.get(id);
    // A helper made here has no past.
    if (Date.parse(opened.last_changed) > started) return [opened, ...since];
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
    if (Date.parse(changes.get(id)[0].last_changed) > started) return json({ entity: id, points: [] });
    return json({ entity: id, points: demoHistory.hours(entity, changes.get(id)[0], from, started) });
  }

  /** Whether an entity only measures: a number that moves by itself, or how the device is doing. */
  function isReading({ capabilities, entity_category }) {
    return entity_category === "diagnostic" || capabilities.kind === "weather" ||
      (capabilities.kind === "sensor" && capabilities.value_type === "number");
  }

  /** The name of the flow each run that sent a command was of. */
  const flowOf = new Map();

  /** Who or what gave an entity a value, for its device's activity. */
  function causeOf({ context: { origin } }, session) {
    if (origin.type === "user") return { kind: "person", name: session.user.name };
    return flowOf.has(origin.run_id) ? { kind: "flow", name: flowOf.get(origin.run_id), extension: { id: "automations", name: "Automations" } } : undefined;
  }

  /** What happened on a device in the last day, newest first. What the visitor did is theirs, what
      a flow did has its name, and nothing is known about who did the made-up rest. */
  function activity({ home, session }, id, readings) {
    if (!home.devices.some((device) => device.id === id)) return refuse(404, `there is no device \`${id}\``);
    const drifting = ["current_temperature", "current_humidity", "position", "duration", "progress", "next_change", "next"];
    const gist = ({ state }) => JSON.stringify(state, (key, value) => (drifting.includes(key) ? undefined : value));
    const said = home.entities
      .filter((entity) => entity.device_id === id && changes.has(entity.id) && (readings || !isReading(entity)))
      .flatMap((entity) => {
        const day = dayOf(home, entity.id).filter(({ state }) => state);
        return day.filter((state, at) =>
          Date.now() - Date.parse(state.last_changed) < 86_400_000 &&
          (entity.capabilities.kind === "event" || at === 0 || gist(state) !== gist(day[at - 1])));
      })
      .map((state) => ({
        what: "changed",
        state,
        by: causeOf(state, session),
      }))
      .sort((a, b) => Date.parse(b.state.last_updated) - Date.parse(a.state.last_updated));
    const most = 200;
    return json({ device: id, changes: said.slice(0, most), ...(said.length > most && { truncated: true }) });
  }

  // --- What Home Assistant kept from before Irori -------------------------------------------

  const HOUR = 3_600_000;
  const YEAR = 365 * 24 * HOUR;
  /** Where Irori's own hours of a sensor begin: a year ago, or earlier once they are imported. */
  const began = new Map();
  const beganAt = (id) => began.get(id) ?? Math.floor((started - YEAR) / HOUR) * HOUR;

  /** The statistics that can be imported, or what importing one sensor's added
      (`crates/irori/src/server/bridged_history.rs`). */
  async function statistics({ home }, extension, request) {
    if (!home.extensions[extension]) return refuse(404, `there is no extension \`${extension}\``);
    const kept = extension !== "homeassistant" ? [] : home.entities.filter(({ protocol, capabilities }) =>
      protocol === extension && capabilities.kind === "sensor" && capabilities.state_class);
    if (request.method === "GET") {
      return json({
        entities: kept.map(({ id, name, device_id, capabilities: { device_class, state_class, unit } }) =>
          ({ entity_id: id, name, device_id, device_class, state_class, unit, since: new Date(beganAt(id)).toISOString() })),
      });
    }
    const { entity_id: id } = await request.json();
    if (!kept.some((entity) => entity.id === id)) return refuse(404, `\`${extension}\` has no hourly statistics of \`${id}\``);
    const since = Math.floor((started - 3 * YEAR) / HOUR) * HOUR;
    const hours = (beganAt(id) - since) / HOUR;
    began.set(id, since);
    return json({ entity_id: id, hours, since: new Date(since).toISOString() });
  }

  // --- The activity log ----------------------------------------------------------------------

  /** What a request that changes something is called in the log, for those answered here
      (`crates/irori/src/server/trail.rs`). */
  const ACTIONS = [
    ["PUT", "/api/place", "place_changed"],
    ["POST", "/api/command", "command"],
    ["PUT", "/api/recorder", "history_kept_changed"],
    ["POST", "/api/areas", "room_added"],
    ["PATCH", "/api/areas/{id}", "room_changed"],
    ["DELETE", "/api/areas/{id}", "room_removed"],
    ["POST", "/api/floors", "floor_added"],
    ["PATCH", "/api/floors/{id}", "floor_changed"],
    ["DELETE", "/api/floors/{id}", "floor_removed"],
    ["PUT", "/api/floorplan", "floorplan_saved"],
    ["POST", "/api/dashboards", "dashboard_started"],
    ["PUT", "/api/dashboards/{id}", "dashboard_saved"],
    ["PATCH", "/api/dashboards/{id}", "dashboard_renamed"],
    ["DELETE", "/api/dashboards/{id}", "dashboard_deleted"],
    ["POST", "/api/dashboards/{id}/versions/{version}/restore", "dashboard_restored"],
    ["DELETE", "/api/dashboards/{id}/draft", "dashboard_draft_discarded"],
    ["PATCH", "/api/entities/{id}", "entity_changed"],
    ["POST", "/api/extensions/{id}/history", "statistics_imported"],
    ["POST", "/api/extensions/{id}/actions/{action_id}", "extension_action_started"],
    ["POST", "/api/helpers/{table}", "helper_added"],
    ["DELETE", "/api/helpers/{table}/{id}", "helper_removed"],
    ["DELETE", "/api/assistant/transcript/{scope}", "conversation_cleared"],
  ].map(([method, address, action]) => [method, new RegExp(`^${address.replace(/\{\w+\}/g, "([^/]+)")}$`), action]);

  /** What a question of the Automations page changes, when it does: what the log calls it, and what it
      was about (`change_of` in `crates/irori/src/server/apps.rs`). */
  function flowChange({ method, params }) {
    switch (method) {
      case "flows.save":
        return ["flow_saved", params.flow?.id];
      case "flows.enable":
        return [params.enabled ? "flow_turned_on" : "flow_turned_off", params.id];
      case "flows.delete":
        return ["flow_deleted", params.id];
      case "home_assistant.bring_over":
        return ["flow_saved"];
      case "versions.restore":
        return ["flow_restored", params.id];
      case "runs.cancel":
        return ["flow_run_cancelled", params.run_id];
      case "tests.save":
        return ["flow_test_saved", params.id];
      case "test":
        return params.dry ? null : ["flow_test_run", params.id];
      default:
        return null;
    }
  }

  /** Writes down what a visitor changed, or tried to. `asked` is a copy of the request. */
  async function writeDown({ activity, session }, asked, path, response) {
    // What the demo doesn't have isn't something Irori refused.
    if (response.status === 403) return;
    if (path === "/api/apps/automations/rpc") {
      const [action, target] = flowChange(await asked.json()) ?? [];
      if (!action) return;
      const detail = response.ok ? undefined : (await response.clone().json()).error;
      note({ activity, session }, response.ok, { action, target, detail });
      return;
    }
    const [, address, action] = ACTIONS.find(([method, pattern]) => method === asked.method && pattern.test(path)) ?? [];
    if (!action) return;
    const row = { target: address.exec(path)[1] };
    if (action === "command" || action === "statistics_imported") {
      const { entity_id, command } = await asked.json();
      const { hours } = command ? {} : await response.clone().json();
      Object.assign(row, { target: entity_id, detail: command ?? (hours == null ? undefined : `${hours} hours`) });
    }
    note({ activity, session }, response.ok, { action, ...row });
  }

  function note({ activity, session }, ok, row) {
    const { id, name } = session.user;
    activity.unshift({
      id: (activity[0]?.id ?? 0) + 1,
      at: new Date().toISOString(),
      actor: { kind: "person", id, name },
      ...row,
      outcome: ok ? "ok" : "failed",
    });
  }

  /** The newest rows first (`crates/irori/src/server/activity.rs`). */
  function activityLog({ activity }, search) {
    const { user, outcome, before, limit } = Object.fromEntries(search);
    const found = activity.filter((row) =>
      (!user || row.actor.id === user) && (!outcome || row.outcome === outcome) && (!before || row.id < Number(before)));
    const entries = found.slice(0, Number(limit ?? 100));
    return json({ entries, ...(found.length > entries.length && { older: entries.at(-1).id }) });
  }

  async function answer(request, { pathname: path, searchParams }) {
    const snapshot = await load();
    const past = request.method === "GET" && /^\/api\/history\/([a-z0-9_.]+?)(\/summary)?$/.exec(path);
    if (past) return lastDay(snapshot, past[1], past[2], searchParams);
    const happened = request.method === "GET" && /^\/api\/devices\/([^/]+)\/activity$/.exec(path);
    if (happened) return activity(snapshot, happened[1], searchParams.get("readings") === "true");
    if (path.startsWith("/api/assistant")) {
      return (await snapshot.chat.answer(request, path, snapshot)) ?? refuse(403, REFUSED);
    }
    const kept = { dashboards: snapshot.boards, helpers: snapshot.helpers, areas: snapshot.rooms, floors: snapshot.rooms, floorplan: snapshot.rooms }[path.split("/")[2]];
    if (kept) {
      const body = ["POST", "PUT", "PATCH"].includes(request.method) ? await request.json().catch(() => ({})) : null;
      const said = await kept.answer(request.method, path, body);
      if (!said) return refuse(403, REFUSED);
      return said.body === null ? new Response(null, { status: said.status }) : json(said.body, said.status);
    }
    const renamed = request.method === "PATCH" && /^\/api\/entities\/([a-z0-9_.]+)$/.exec(path);
    if (renamed && entityOf(snapshot.home, renamed[1])?.protocol === "helpers") {
      return snapshot.helpers.rename(renamed[1], (await request.json()).name);
    }
    // The page reads the log of what's installed, to mark an extension that has trouble.
    const log = request.method === "GET" && /^\/api\/extensions\/([a-z_]+)\/log$/.exec(path);
    if (log && snapshot.catalog.some((entry) => entry.id === log[1] && entry.installed)) {
      return json({ lines: [] });
    }
    const imported = ["GET", "POST"].includes(request.method) && /^\/api\/extensions\/([a-z_]+)\/history$/.exec(path);
    if (imported) return statistics(snapshot, imported[1], request);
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
      case "GET /api/users":
        return json(snapshot.users);
      case "GET /api/audit":
        return activityLog(snapshot, searchParams);
      case "GET /api/place":
        return json(snapshot.place);
      case "PUT /api/place":
        snapshot.place = await request.json();
        snapshot.automations.homeChanged();
        return json(snapshot.place);
      case "POST /api/apps/automations/rpc":
        return askApp(snapshot, await request.json());
      case "GET /api/recorder":
        return json(snapshot.recorder);
      case "PUT /api/recorder":
        return json((snapshot.recorder = await request.json()));
      case "GET /api/network":
        return json(snapshot.network);
      case "POST /api/extensions/demo/actions/scan_network":
        return scan(snapshot);
      case "POST /api/command":
        return carryOut(snapshot, await request.json());
      default:
        return refuse(403, REFUSED);
    }
  }

  /** A question of the Automations page (`crates/irori/src/server/apps.rs`). */
  async function askApp({ automations }, { method, params = null }) {
    try {
      return json({ value: await automations.ask(method, params) });
    } catch (error) {
      return refuse(error.status ?? 422, error.message);
    }
  }

  /** Looks at the networks again, for as long as the Demo extension takes. */
  function scan({ home, network }) {
    const { demo } = home.extensions;
    const tell = () => {
      for (const socket of sockets) socket.say({ type: "changed" });
    };
    if (demo.open_actions?.scan_network) return new Response(null, { status: 204 });
    demo.open_actions = { scan_network: { closes_in_ms: SCAN_TAKES } };
    tell();
    setTimeout(() => {
      demo.open_actions = {};
      for (const one of network.networks) {
        if (one.scanned_at) one.scanned_at = new Date().toISOString();
      }
      tell();
    }, SCAN_TAKES);
    return new Response(null, { status: 204 });
  }

  function ours(url) {
    return url.host === location.host && url.pathname.startsWith("/api/");
  }

  window.fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : input, location.href);
    if (!ours(url)) return realFetch(input, init);
    const request = new Request(input, init);
    const asked = request.method === "GET" ? null : request.clone();
    const response = await answer(request, url);
    if (asked) await writeDown(await load(), asked, url.pathname, response);
    return response;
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
      body:has(.studio.docked, .ask-pop) .demo-banner { display: none; }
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

  // Flows run whether or not anybody looks at them, but the page itself comes first.
  window.addEventListener("load", () => {
    setTimeout(() => load().then(({ automations }) => automations.started()).catch((error) => console.error(error)), 1000);
  });
})();
