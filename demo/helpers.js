// "Try Irori": the helpers and the floorplan of the faked server.
//
// What a helper would be and say, and what a change makes of the plan, is worked out by Irori's
// own code, compiled for the browser (`demo/rules`). It is only fetched when somebody opens the
// helper builder or changes the plan. Helpers are kept in this page, like every other change.
// `fake.js` uses this.
const demoHelpers = (fetchRules, irori) => {
  "use strict";

  const { home, there, dayOf, add, remove, itself, changed, timeZone } = irori;

  // --- Irori's rules ---------------------------------------------------------------------------

  let rules;
  /** Asks `demo/rules` one question. Throws what is wrong as a sentence. */
  async function ask(question) {
    rules ??= fetchRules().then((bytes) => WebAssembly.instantiate(bytes)).then(({ instance }) => instance.exports);
    let of;
    try {
      of = await rules;
    } catch (error) {
      rules = undefined;
      throw error;
    }
    const asked = new TextEncoder().encode(JSON.stringify(question));
    const at = of.room(asked.length);
    new Uint8Array(of.memory.buffer).set(asked, at);
    const said = of.ask(at, asked.length);
    const length = new DataView(of.memory.buffer).getUint32(said, true);
    const answer = JSON.parse(new TextDecoder().decode(new Uint8Array(of.memory.buffer, said + 4, length)));
    of.done(said, length + 4);
    if ("error" in answer) throw new Error(answer.error);
    return answer.ok;
  }

  // --- The helpers there are ---------------------------------------------------------------------

  /** By table, then by id: each helper's settings, as in `extensions/helpers.toml`. */
  const file = {};
  /** By the entity it is: `{ table, id, settings, entities, sources, computed }`. */
  const made = new Map();
  const timers = new Map();
  // Those the home was recorded with. Only lists: the others also have a clock, or something
  // they are worked out from.
  for (const { kind: table, id, entity_id, entities, ...settings } of there) {
    if (table !== "lists") throw new Error(`the demo can't take over a recorded helper of \`${table}\``);
    file[table] = { ...file[table], [id]: settings };
    made.set(entity_id, { table, id, settings, main: true, entities, reads: [], computed: false });
  }

  /** An id from a name, as `irori_core::new_area_id` makes one. */
  const slug = (name, or = "area") =>
    name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+/, "").slice(0, 64).replace(/_+$/, "") || or;
  /** `base`, or `base_2`, `base_3`, … until one is free. */
  function free(base, taken) {
    let id = base;
    for (let n = 2; taken(id); n += 1) id = `${base}_${n}`;
    return id;
  }

  /** The entities a helper's settings name. */
  function named(settings) {
    const ids = new Set(home().entities.map(({ id }) => id));
    return Object.values(settings).flat().filter((value) => typeof value === "string" && ids.has(value));
  }

  async function preview(table, id, settings) {
    const read = named(settings);
    const changes = Object.fromEntries(read.map((entity) => [entity, dayOf(entity)]));
    // Two changes in one millisecond are told apart by a later time for the second.
    const last = Object.values(changes).map((day) => Date.parse(day.at(-1)?.last_updated ?? 0));
    return ask({
      ask: "preview",
      kind: table,
      id,
      settings,
      entities: home().entities.filter((entity) => read.includes(entity.id)),
      changes,
      now: new Date(Math.max(Date.now(), ...last)).toISOString(),
      time_zone: timeZone,
    });
  }

  const problem = (why) => (why ? { problem: why } : {});

  /** The id a helper would get and the entities it would be, as `free_helper_id` in the server. */
  async function wouldBe(table, settings) {
    const name = settings.name?.trim();
    if (!name) throw new Error("`name`: a name must not be empty");
    const plain = slug(name);
    const check = (id) => ask({ ask: "check", kind: table, id, settings });
    const taken = (entities) => entities.some((entity) => home().entities.some(({ id }) => id === entity));
    let id = plain;
    let entities = await check(id);
    const wanted = entities;
    for (let n = 2; file[table]?.[id] || taken(entities); n += 1) {
      id = `${plain}_${n}`;
      entities = await check(id);
    }
    await ask({ ask: "check_all", helpers: { ...file, [table]: { ...file[table], [id]: settings } } });
    return { kind: table, id, entity_id: entities[0], entities, taken: id === plain ? [] : wanted };
  }

  /** What a helper starts as when its preview has nothing to say. */
  function start(kind, settings) {
    if (kind === "timer") return { kind, state: "idle", duration: settings.duration ?? 0 };
    if (kind === "climate") {
      const reading = valueOf(settings.room_temperature)?.value;
      return { kind, hvac_mode: "off", hvac_action: "off", target_temperature: 20, current_temperature: reading ?? null };
    }
    return null;
  }

  const stateOf = (id) => home().states.find(({ entity_id }) => entity_id === id);
  const valueOf = (id) => stateOf(id)?.state;

  async function make(table, settings) {
    const would = await wouldBe(table, settings);
    const { described, said, computed } = await preview(table, would.id, settings);
    file[table] = { ...file[table], [would.id]: settings };
    const now = said.at(-1);
    described.forEach((one, i) => {
      const id = would.entities[i];
      const source = table === "switch_as" && home().entities.find((entity) => entity.id === settings.switch);
      const area = source && (source.area_id ?? home().devices.find((device) => device.id === source.device_id)?.area_id);
      add({
        id,
        protocol: "helpers",
        unique_id: one.unique_id,
        name: one.name,
        ...(area && { area_id: area }),
        capabilities: one.capabilities,
      }, (i === 0 && now?.state) || start(one.capabilities.kind, settings), i === 0 ? problem(now?.problem) : {});
      made.set(id, { table, id: would.id, settings, main: i === 0, entities: would.entities, reads: named(settings), computed });
    });
    changed();
    return would;
  }

  function unmake(table, id) {
    if (!file[table]?.[id]) return false;
    delete file[table][id];
    for (const [entity, helper] of made) {
      if (helper.table !== table || helper.id !== id) continue;
      clearTimeout(timers.get(entity));
      made.delete(entity);
      remove(entity);
    }
    changed();
    return true;
  }

  // --- What they go on to say -----------------------------------------------------------------------

  /** Works a helper out again from what it reads. */
  async function workOut(entity) {
    const helper = made.get(entity);
    const said = await preview(helper.table, helper.id, helper.settings).then((one) => one.said.at(-1), () => null);
    if (!said || !made.has(entity)) return;
    const before = stateOf(entity);
    const attributes = problem(said.problem);
    if (JSON.stringify([before.state ?? null, before.attributes ?? {}]) === JSON.stringify([said.state, attributes])) return;
    itself(entity, said.state, attributes);
  }

  /** Tells the helpers that `entity` changed. */
  function heard(entity) {
    for (const [id, helper] of made) {
      if (!helper.reads.includes(entity) || id === entity) continue;
      if (helper.computed) workOut(id);
      if (helper.table === "room_thermostats" && entity === helper.settings.room_temperature) {
        itself(id, { ...valueOf(id), current_temperature: valueOf(entity)?.value ?? null });
      }
    }
  }

  /** The kinds that look back change as time passes. */
  function minute() {
    setTimeout(() => {
      for (const [id, helper] of made) if (helper.computed || helper.table === "schedules") workOut(id);
      minute();
    }, 60_000);
  }
  minute();

  const until = (seconds) => new Date(Date.now() + seconds * 1000).toISOString();
  const happened = (entity, event_type) => itself(entity, { kind: "event", event_type }, {}, true);

  /** `crates/irori-helpers/src/timer.rs`. */
  function timer(entity, helper, command, data) {
    const now = valueOf(entity);
    const idle = { kind: "timer", state: "idle", duration: now.duration };
    const event = helper.entities[1];
    const left = now.finishes_at ? (Date.parse(now.finishes_at) - Date.now()) / 1000 : now.remaining;
    const run = (seconds) => {
      clearTimeout(timers.get(entity));
      timers.set(entity, setTimeout(() => {
        itself(entity, idle);
        happened(event, "finished");
      }, seconds * 1000));
      return { kind: "timer", state: "active", duration: now.duration, finishes_at: until(seconds) };
    };
    const stop = () => clearTimeout(timers.get(entity));
    switch (command) {
      case "start": {
        const seconds = data.duration ?? (now.state === "paused" ? now.remaining : now.duration);
        if (!seconds) throw new Error("it has no duration of its own, so `start` has to say one");
        return [run(seconds), [event, "started"]];
      }
      case "pause":
        if (now.state !== "active") throw new Error("it is not running");
        stop();
        return [{ kind: "timer", state: "paused", duration: now.duration, remaining: Math.max(0, left) }, [event, "paused"]];
      case "cancel":
        stop();
        return [idle, now.state === "idle" ? null : [event, "cancelled"]];
      case "finish":
        if (now.state === "idle") throw new Error("it is not running");
        stop();
        return [idle, [event, "finished"]];
      case "change":
        if (now.state !== "active") throw new Error("it is not running");
        return [run(Math.max(0, left + data.by)), null];
      default:
        return null;
    }
  }

  /** How many items there have ever been. An item's id comes from it, and is never used again. */
  let items_ever = Math.max(0, ...home().states.flatMap(({ state }) => state?.items ?? [])
    .map(({ id }) => Number(id.replace("item-", ""))));

  /** `crates/irori-helpers/src/list.rs`: the items after a command, or null for another one. */
  function list(items, command, data) {
    const named = () => {
      const text = data.item.trim().toLowerCase();
      const one = items.find(({ id }) => id === data.item) ?? items.find((item) => item.text.toLowerCase() === text);
      if (!one) throw new Error(`there is no item \`${data.item}\``);
      return one;
    };
    switch (command) {
      case "add_item":
        return [...items, { id: `item-${(items_ever += 1)}`, text: data.item.trim(), done: false }];
      case "update_item": {
        const one = named();
        const next = { ...one, text: data.rename?.trim() ?? one.text, done: data.status ? data.status === "completed" : one.done };
        return items.map((item) => (item === one ? next : item));
      }
      case "remove_item": {
        const one = named();
        return items.filter((item) => item !== one);
      }
      case "remove_completed_items":
        return items.filter(({ done }) => !done);
      default:
        return null;
    }
  }

  /** What a command to a helper does: `{ value }` it then has, with `then` for what follows, or
      `{ pass }`, the commands to send to others. Null for an entity that is no helper, or a
      command no helper has a rule of its own for. */
  function told(entity, command, data) {
    const helper = made.get(entity);
    if (!helper) return null;
    const now = valueOf(entity);
    const { settings } = helper;
    switch (helper.table) {
      case "texts":
      case "dates":
      case "times":
      case "datetimes": {
        if (command !== "set_value") return null;
        const kind = helper.table.slice(0, -1);
        return { value: { kind, value: kind === "time" ? data.value.padEnd(8, ":00") : data.value } };
      }
      case "numbers":
      case "counters": {
        if (command !== "increment" && command !== "decrement") return null;
        const { min, max, step } = home().entities.find(({ id }) => id === entity).capabilities;
        const by = (data.by ?? step) * (command === "increment" ? 1 : -1);
        return { value: { ...now, value: Math.min(max, Math.max(min, now.value + by)) } };
      }
      case "buttons":
        return command === "press" ? { value: now, then: () => happened(helper.entities[1], "pressed") } : null;
      case "timers": {
        const next = timer(entity, helper, command, data);
        return next && { value: next[0], then: () => next[1] && happened(...next[1]) };
      }
      case "lists": {
        const items = list(now.items, command, data);
        return items && { value: { kind: "todo", open: items.filter(({ done }) => !done).length, items } };
      }
      case "groups":
        return { pass: settings.members.map((member) => [member, command, data]) };
      case "switch_as": {
        const on = { turn_on: true, open: true, lock: true, turn_off: false, close: false, unlock: false }[command];
        if (on === undefined) return null;
        return { pass: [[settings.switch, on !== !!settings.invert ? "turn_on" : "turn_off", {}]] };
      }
      case "room_thermostats": {
        const next = { ...now };
        if (command === "turn_on") next.hvac_mode = "heat";
        else if (command === "turn_off") next.hvac_mode = "off";
        else if (command === "set_hvac_mode") next.hvac_mode = data.hvac_mode;
        else if (command === "set_temperature") Object.assign(next, { target_temperature: data.temperature, hvac_mode: data.hvac_mode ?? now.hvac_mode });
        else return null;
        next.hvac_action = next.hvac_mode === "off" ? "off" : next.current_temperature < next.target_temperature ? "heating" : "idle";
        const valve = next.hvac_mode === "off" ? ["turn_off", {}] : ["set_temperature", { temperature: next.target_temperature, hvac_mode: "heat" }];
        return { value: next, pass: settings.valves.map((one) => [one, ...valve]) };
      }
      default:
        return null;
    }
  }

  // --- The API ----------------------------------------------------------------------------------------

  const said = (body, status = 200) => ({ body, status });
  const refused = (status, error) => ({ body: { error }, status });

  /** Answers a request to `/api/helpers…`, or null for one there is not. */
  async function answer(method, path, body) {
    const [, table, what] = /^\/api\/helpers(?:\/([a-z_]+)(?:\/([a-z0-9_]+))?)?$/.exec(path) ?? [];
    if (method === "GET" && path === "/api/helpers") {
      return said([...made].filter(([, helper]) => helper.main).map(([entity, helper]) =>
        ({ ...helper.settings, kind: helper.table, id: helper.id, entity_id: entity, entities: helper.entities })));
    }
    if (!table) return null;
    if (method === "DELETE" && what) {
      return unmake(table, what) ? { body: null, status: 204 } : refused(400, `there is no helper \`${what}\``);
    }
    if (method !== "POST") return null;
    try {
      if (!what) return said(await make(table, body), 201);
      if (what === "check") return said(await wouldBe(table, body));
      if (what !== "preview") return null;
      const name = body.name?.trim() || "Preview";
      const id = slug(name);
      const { described: [first], said: states, computed } = await preview(table, id, { ...body, name });
      const entity = { id: `${first.capabilities.kind}.${id}`, protocol: "helpers", unique_id: `preview-${id}`, name, capabilities: first.capabilities };
      const context = { id: "01JGFJJZ00FPVV4AEYT5NTJCV7", origin: { type: "system" } };
      return said({
        entity,
        states: states.map(({ at, state, problem: why }) => ({
          entity_id: entity.id, availability: "available", ...(state && { state }), attributes: problem(why),
          last_changed: at, last_updated: at, last_reported: at, context,
        })),
        computed,
      });
    } catch (error) {
      return refused(400, error.message);
    }
  }

  /** Gives a helper another name. Its button's event is named after it. */
  function rename(entity, name) {
    const helper = made.get(entity);
    if (!name?.trim()) return new Response(JSON.stringify({ error: "a helper always has a name; send the new one" }), { status: 400 });
    helper.settings.name = name.trim();
    for (const one of home().entities) if (helper.entities.includes(one.id)) one.name = name.trim();
    changed();
    return new Response(null, { status: 204 });
  }

  return { ask, answer, told, heard, wouldBe, rename, slug, free };
};
