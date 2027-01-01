// "Try Irori": the assistant's side of the faked server.
//
// The chat is the page's own, and so is everything around it. A question goes to a relay
// (`assistant/worker.mjs`) with what the model has to know of the home. The relay has the model
// and a limit on how often it is asked. That is the only thing in the demo that leaves the
// browser.
//
// In Irori the model calls tools. Here it writes what it would have called them with into its
// answer, in blocks the visitor doesn't see: a dashboard's files, a helper's settings, a flow, a
// change to the floorplan. This takes them out, does what Irori does with them, and tells the page in
// the words Irori uses. What is refused goes back to the model to put right, as in Irori.
//
// `fake.js` uses this. In a demo built without a relay's address the assistant is not set up.
const demoChat = (relay, send, irori) => {
  "use strict";

  const { dayOf, boards, helpers, rooms, automations, guide } = irori;

  /** What the relay takes, in characters (`MOST` in `assistant/worker.mjs`). */
  const MOST = { message: 4_000, home: 90_000, about: 100, turn: 1_200, turns: 6, again: 60_000 };
  /** How long the relay may take to begin an answer. */
  const PATIENCE = 60_000;
  /** How often the model may put right what Irori refused. */
  const TRIES = 2;

  /** Why there is no answer, by what the relay says. */
  const SORRY = {
    visitor: "You have reached today's limit of questions in this demo. Try again tomorrow.",
    day: "Today's limit of questions in this demo is reached. Try again tomorrow.",
    model: "The model did not answer. Try again.",
  };

  /** What was said in each conversation, and the question being answered in it. */
  const said = new Map();
  const answering = new Map();

  // --- The home in words ------------------------------------------------------------------------

  const areaOf = (home, entity) =>
    entity.area_id ?? home.devices.find(({ id }) => id === entity.device_id)?.area_id;
  const areaName = (home, id) => home.areas.find((area) => area.id === id)?.name ?? "Elsewhere";
  const clock = (at) =>
    new Date(at).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });

  /** An entity's name with its device's, unless one says the other. */
  function nameOf(home, entity) {
    const device = home.devices.find(({ id }) => id === entity.device_id)?.name;
    if (!device || entity.name.includes(device)) return entity.name;
    return device.includes(entity.name) ? device : `${device} ${entity.name}`;
  }

  /** What a value says, as a person would. Null when there is nothing to say. */
  function words(entity, value) {
    const unit = entity.capabilities.unit ? ` ${entity.capabilities.unit}` : "";
    switch (value?.kind) {
      case "light":
        if (!value.on) return "off";
        return value.brightness ? `on at ${Math.round((value.brightness / 255) * 100)} %` : "on";
      case "switch":
        return value.on ? "on" : "off";
      case "binary_sensor": {
        const [yes, no] = {
          door: ["open", "closed"],
          window: ["open", "closed"],
          opening: ["open", "closed"],
          motion: ["movement", "no movement"],
          occupancy: ["somebody is there", "nobody is there"],
          smoke: ["smoke", "no smoke"],
          moisture: ["wet", "dry"],
        }[entity.capabilities.device_class] ?? ["yes", "no"];
        return value.on ? yes : no;
      }
      case "sensor":
      case "number":
        return value.value == null ? null : `${value.value}${unit}`;
      case "climate":
      case "water_heater": {
        const mode = value.hvac_mode ?? value.operation_mode;
        const target = value.target_temp_low == null
          ? value.target_temperature ?? "nothing"
          : `${value.target_temp_low} to ${value.target_temp_high}`;
        return `${value.current_temperature} °C, set to ${target} °C, mode ${mode}`;
      }
      case "media_player":
        return value.title ? `${value.state}, ${value.title}` : value.state;
      case "vacuum":
        return value.activity;
      case "weather":
        return `${value.condition}, ${value.temperature} °C, humidity ${value.humidity} %, wind ${value.wind_speed} km/h`;
      case "calendar": {
        // Without a time it lasts all day.
        const event = ({ summary, start, start_time, end_time }) =>
          `${summary}, ${start}${start_time ? ` from ${start_time.slice(0, 5)} to ${end_time.slice(0, 5)}` : ", all day"}`;
        if (!value.event) return "no events";
        return value.on
          ? `on now: ${event(value.event)}${value.next ? `; next: ${event(value.next)}` : ""}`
          : `next event: ${event(value.event)}`;
      }
      case "todo": {
        const which = (done) => value.items.filter((item) => item.done === done).map(({ text }) => text).join(", ") || "nothing";
        return `to do: ${which(false)}; done: ${which(true)}`;
      }
      case "lock":
      case "cover":
      case "camera":
        return value.state;
      default:
        return null;
    }
  }

  const stateOf = (home, entity) => home.states.find(({ entity_id }) => entity_id === entity.id);

  function line(home, entity) {
    const state = stateOf(home, entity);
    const now = state?.availability === "available" ? words(entity, state.state) : null;
    if (now === null) return null;
    // A number changes all the time; for the others it is worth knowing since when.
    const since = typeof state.state.value === "number" || !["lock", "cover", "binary_sensor", "light", "switch"].includes(state.state.kind)
      ? ""
      : ` (since ${clock(state.last_changed)})`;
    return `- ${nameOf(home, entity)}: ${now}${since}`;
  }

  /** The whole home, a room at a time, without what only matters when something is broken. */
  function everything(home) {
    const rooms = new Map();
    for (const entity of home.entities) {
      const text = entity.entity_category ? null : line(home, entity);
      if (!text) continue;
      const room = areaName(home, areaOf(home, entity));
      rooms.set(room, [...(rooms.get(room) ?? []), text]);
    }
    return [...rooms].map(([room, lines]) => `${room}:\n${lines.join("\n")}`).join("\n\n");
  }

  /** One device with all it has, and what its last day was like. */
  function oneDevice(home, device) {
    const lines = [];
    for (const entity of home.entities.filter(({ device_id }) => device_id === device.id)) {
      const text = line(home, entity);
      if (!text) continue;
      lines.push(text);
      const day = dayOf(entity.id).filter(({ state }) => state);
      const numbers = day.map(({ state }) => state.value).filter((value) => typeof value === "number");
      if (numbers.length > 2) {
        lines.push(`  last 24 hours: lowest ${Math.min(...numbers)}, highest ${Math.max(...numbers)}`);
      } else if (!numbers.length && day.length > 1) {
        // Newest first, each with how long it lasted. A model given only the moments of change,
        // or only from when to when, takes the end of one state for its start.
        const spells = day.map(({ state, last_changed }, i) => {
          const next = day[i + 1];
          const lasted = (Date.parse(next?.last_changed ?? new Date()) - Date.parse(last_changed)) / 60_000;
          return `at ${clock(last_changed)} it became ${words(entity, state)}, for ${Math.max(1, Math.round(lasted))} min${next ? "" : " until now"}`;
        });
        lines.push(...["  last 24 hours, newest first:", ...spells.slice(-8).reverse().map((spell) => `  * ${spell}`)]);
      }
    }
    return `${device.name}, in ${areaName(home, device.area_id)}:\n${lines.join("\n")}`;
  }

  /** An entity as somebody building with it needs it: its id, what it is and what it can be. */
  function entry(home, entity) {
    const { kind, unit, options, device_class, ...can } = entity.capabilities;
    const value = stateOf(home, entity)?.state;
    const { kind: _, ...now } = value ?? {};
    const of = [device_class, unit && `in ${unit}`, options && `one of ${options.join(", ")}`,
      kind !== "sensor" && Object.keys(can).length && JSON.stringify(can)].filter(Boolean);
    return `- ${entity.id} "${nameOf(home, entity)}"${of.length ? ` (${of.join("; ")})` : ""} now ${JSON.stringify(now)}`;
  }

  /** Every entity a person would show or use, by room (`dashboard_home` in the server). */
  function entries(home) {
    const byRoom = new Map();
    for (const entity of home.entities) {
      if (entity.entity_category || entity.id.startsWith("update.")) continue;
      const room = areaName(home, areaOf(home, entity));
      byRoom.set(room, [...(byRoom.get(room) ?? []), entry(home, entity)]);
    }
    return `The home's entities by room: id, name, what it is, and its state now. Use these ids exactly.\n${
      [...byRoom].map(([room, lines]) => `${room}:\n${lines.join("\n")}`).join("\n")}\n`;
  }

  /** A dashboard's description as the model reads and edits it. Who may open it is not its business. */
  const describe = ({ people, ...rest }) => JSON.stringify(rest);

  /** The dashboard on the screen, with its files. */
  function onScreen(id, { dashboard, files, fresh }) {
    if (fresh) return `The dashboard \`${id}\` is new and empty: write all of it.\n`;
    return `The dashboard \`${id}\` as it is on the screen now. dashboard.json: ${describe(dashboard)}\n${
      Object.entries(files).map(([path, text]) => `\`\`\`file:${path}\n${text.replace(/\n?$/, "\n")}\`\`\`\n`).join("")}`;
  }

  /** One floor as it is drawn (`plan_brief` in the server). */
  function drawn(home, plan, floor) {
    const level = { walls: [], areas: [], devices: [], ...plan.floors?.[floor] };
    const at = ([x, y]) => `[${x},${y}]`;
    const room = (id) => `\`${id}\` (${areaName(home, id)})`;
    const walls = level.walls.map(({ from, to, openings = [] }, i) => {
      const length = Math.round(Math.hypot(to[0] - from[0], to[1] - from[1]));
      const holes = openings.map(({ kind, at: where, width }, n) => `; opening ${n + 1}: ${kind} at ${where}, ${width} wide`);
      return `${i + 1}. ${at(from)} to ${at(to)}, ${length} cm long${holes.join("")}`;
    });
    const untraced = home.areas.filter(({ id }) => !level.areas.some(({ area }) => area === id)).map(({ id }) => room(id));
    return [
      `The floor \`${floor}\` as drawn. Whole centimetres; x runs right and y runs down the page.`,
      walls.length ? `Walls:\n${walls.join("\n")}` : "No walls are drawn.",
      `The first wall you add is number ${walls.length + 1}, the second ${walls.length + 2}, and so on.`,
      `Rooms traced:\n${level.areas.map(({ area, points }) => `- ${room(area)}: ${points.map(at).join(" ")}`).join("\n") || "none"}`,
      `Rooms not traced yet: ${untraced.join(", ") || "none"}`,
      `Floors: ${home.floors.map(({ id, name, level: storey }) => `\`${id}\` (${name}, level ${storey})`).join(", ")}`,
      `Devices placed:\n${level.devices.map(({ device, entity, at: where }) =>
        `- ${home.devices.find(({ id }) => id === device)?.name ?? entity ?? device} at ${at(where)}`).join("\n") || "none"}`,
    ].join("\n");
  }

  /** What Settings has to say about the demo. */
  function settings({ health, catalog }) {
    const installed = catalog.filter((entry) => entry.installed);
    return `Irori version ${health.version}, running normally, no errors in the logs.
Assistant: ${MODEL}, hosted by Cloudflare.
Installed extensions, all running: ${installed.map(({ name, installed_version }) => `${name} ${installed_version}`).join(", ")}.
Extensions that can be added: ${catalog.filter((entry) => !entry.installed).map(({ name }) => name).join(", ") || "none"}.
Irori is free and open source, and keeps the home's data on the computer it runs on.`;
  }

  /** Every automation in a line (`automations_brief` in the server). */
  async function flows() {
    const listed = await automations.ask("flows.list", {}).catch((error) => error);
    if (listed instanceof Error) return `The home's automations could not be read: ${listed.message}.`;
    const state = { armed: "on", disabled: "turned off" };
    const lines = listed.flows.map(({ name, state: is, reason, problems, last_run: last }) => {
      const ran = last ? `last run at ${clock(last.started_at)}, ${last.outcome} (${last.summary})` : "has not run yet";
      return `- ${name}: ${state[is] ?? `cannot run: ${reason}`}; ${ran}${problems ? `; problems: ${problems}` : ""}`;
    });
    return `The home's automations:\n${lines.join("\n") || "none"}`;
  }

  /** One automation: what the extension says about it, and the flow to change. Null when there is
      no such one. */
  async function oneFlow(id) {
    try {
      const { text } = await automations.ask("flow.brief", { id, budget: MOST.home / 4 });
      const { flow } = await automations.ask("flow.source", { id });
      return `${text}\n\nThe whole flow as it is saved:\n${JSON.stringify(flow)}`;
    } catch {
      return null;
    }
  }

  /** What a conversation is about, or null when there is no such one. `kind` picks the relay's
      instructions. */
  async function subject(snapshot, scope, plan) {
    const { home } = snapshot;
    const now = `It is ${new Date().toLocaleString("en-GB", { dateStyle: "full", timeStyle: "short" })}.\n\n`;
    const [kind, id] = scope.split(":");
    if (kind === "device") {
      const device = home.devices.find((one) => one.id === id);
      return device ? { kind: "home", about: device.name, home: now + oneDevice(home, device) } : null;
    }
    if (kind === "general") {
      return { kind: "home", about: "the whole home", home: `${now}${everything(home)}\n\n${await flows()}` };
    }
    if (kind === "settings") return { kind: "home", about: "Irori's settings", home: now + settings(snapshot) };
    if (kind === "floorplan" && home.floors.some((floor) => floor.id === id)) {
      const text = `${drawn(home, plan ?? home.floorplan, id)}\n\n${now}${everything(home)}\n\n${await flows()}`;
      return { kind: plan ? "plan" : "home", about: "the floorplan", home: text };
    }
    if (kind === "helpers") {
      const kinds = await helpers.ask({ ask: "guide" });
      return { kind, about: "a new helper", home: `${kinds}\n\n${now}${entries(home)}` };
    }
    if (scope === "new-automation") return { kind: "new_automation", about: "a new automation", home: now + entries(home) };
    if (kind === "automation") {
      const flow = await oneFlow(id);
      return flow && { kind, about: "one automation", home: `${now}${flow}\n\n${entries(home)}` };
    }
    const board = kind === "dashboard" ? boards.now(id) : null;
    if (!board) return null;
    return {
      kind: board.fresh ? "new_dashboard" : "dashboard",
      about: `the dashboard ${id}`,
      home: `${onScreen(id, board)}\n${entries(home)}\n${await guide()}`,
    };
  }

  // --- A question and its answer ------------------------------------------------------------------

  /** Asks the relay, and gives each piece of the answer to `heard`. Throws `{ why }` when there
      is no answer. */
  async function ask(question, stopping, heard) {
    const patience = new AbortController();
    const waiting = setTimeout(() => patience.abort(), PATIENCE);
    stopping.signal.addEventListener("abort", () => patience.abort());
    if (stopping.signal.aborted) patience.abort();
    try {
      await listen(question, patience.signal, (delta) => {
        clearTimeout(waiting);
        heard(delta);
      });
    } finally {
      clearTimeout(waiting);
    }
  }

  async function listen(question, signal, heard) {
    const response = await send(relay, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(question),
      credentials: "omit",
      referrerPolicy: "no-referrer",
      signal,
    });
    if (!response.ok) {
      const { error } = await response.json().catch(() => ({}));
      throw { why: error };
    }
    const decoder = new TextDecoder();
    const reader = response.body.getReader();
    let rest = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) throw { why: "model" };
      rest += decoder.decode(value, { stream: true });
      const events = rest.split("\n\n");
      rest = events.pop();
      for (const event of events) {
        const { delta, done: complete, error } = JSON.parse(event.slice("data: ".length));
        if (error) throw { why: error };
        if (complete) return;
        heard(delta);
      }
    }
  }

  // --- What the model makes --------------------------------------------------------------------------

  /** Splits an answer, as it comes, into words and blocks. A block starts with a line such as
      ```` ```file:index.html ```` and ends with ```` ``` ````. Any other code stays with the words. */
  function splitter(said, wrote) {
    const OPENS = /^\s*```(file:|edit:|helper\b|flow\b|plan\b|rooms\b)\s*(\S*)\s*$/;
    let line = "";
    let block = null;
    let midLine = false;
    const end = () => {
      const opens = !block && OPENS.exec(line);
      if (opens) {
        block = { kind: opens[1].replace(":", ""), path: opens[2].replace(/^\.\//, ""), text: "", open: true };
        wrote(block);
      } else if (block && line.trim() === "```") {
        block.open = false;
        wrote(block);
        block = null;
      } else if (block) {
        block.text += line;
        wrote(block);
      } else {
        said(line);
      }
      line = "";
    };
    return {
      push(piece) {
        for (const letter of piece) {
          line += letter;
          if (letter === "\n") {
            if (midLine) said(line);
            else end();
            if (midLine) line = "";
            midLine = false;
          } else if (!block && (midLine || !"```".startsWith(line.trim().slice(0, 3)))) {
            said(line);
            line = "";
            midLine = true;
          }
        }
      },
      finish() {
        if (line && midLine) said(line);
        else if (line) end();
        if (block) {
          block.open = false;
          wrote(block);
        }
      },
    };
  }

  /** `text` with the changes of an `edit:` block made to it. Throws when one doesn't fit. */
  function edited(path, text, changes) {
    const parts = [...changes.matchAll(/^<{4,}[^\n]*\n([\s\S]*?)^={4,}[^\n]*\n([\s\S]*?)^>{4,}[^\n]*$/gm)];
    if (!parts.length) throw new Error(`the edit of ${path} has no <<<<, ==== and >>>> lines`);
    for (const [, before, after] of parts) {
      let from = text.indexOf(before);
      let length = before.length;
      let more = text.indexOf(before, from + 1) >= 0;
      if (from < 0 || !before.trim()) {
        // The same lines, indented another way.
        const loose = before.trim() && before.trim().split(/\s*\n\s*/)
          .map((one) => one.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("\\s*\\n\\s*");
        const [found, another] = loose ? text.matchAll(new RegExp(`[ \\t]*${loose}[ \\t]*\\n?`, "g")) : [];
        if (!found) throw new Error(`these lines are not in ${path}, so nothing was changed:\n${before}`);
        from = found.index;
        length = found[0].length;
        more = !!another;
      }
      if (more) {
        throw new Error(`these lines are in ${path} more than once, so nothing was changed. Copy more of the lines around them:\n${before}`);
      }
      text = text.slice(0, from) + after + text.slice(from + length);
    }
    return text;
  }

  const read = (what, text) => {
    try {
      return JSON.parse(text);
    } catch (error) {
      throw new Error(`${what} is not JSON: ${error.message}`);
    }
  };

  /** The dashboard with the blocks of an answer in it. */
  function assembled({ dashboard, files }, blocks) {
    const next = { dashboard: { ...dashboard }, files: { ...files } };
    for (const { kind, path, text } of blocks) {
      if (path === "dashboard.json") {
        const { name, description, icon, theme, entities, control } =
          read(path, kind === "edit" ? edited(path, describe(next.dashboard), text) : text);
        const given = Object.entries({ name, description, icon, theme, entities, control });
        Object.assign(next.dashboard, Object.fromEntries(given.filter(([, value]) => value !== undefined)));
      } else if (kind === "file") {
        next.files[path] = text;
      } else if (next.files[path] === undefined) {
        throw new Error(`there is no file ${path} to edit`);
      } else {
        next.files[path] = edited(path, next.files[path], text);
      }
    }
    return next;
  }

  /** What Irori asks of a dashboard the assistant wrote (`unfit` in the server). */
  function unfit({ dashboard, files }) {
    if (dashboard.name.trim().toLowerCase() === "dashboard") return "Give the dashboard a name of its own in dashboard.json, from what the person asked for.";
    if (!dashboard.icon?.trim()) return "Give the dashboard an `icon` in dashboard.json: SVG path data for a line glyph in a 24 by 24 box.";
    if (!(dashboard.entities?.length || dashboard.control?.length)) return "Name the entities the page uses in `entities` and `control` of dashboard.json.";
    if (!Object.values(files).some((text) => /data-irori-ask|irori\.ask\(/.test(text))) return "The page has no button to ask for changes. Add a button with the attribute `data-irori-ask`.";
    const missing = [...files["index.html"].matchAll(/<(?:script|link)\b[^>]*\s(?:src|href)=["'](?!\/irori\/|data:)([^"']+)/gi)]
      .map(([, path]) => path.replace(/^\.\//, "")).filter((path) => files[path] === undefined);
    return missing.length ? `index.html uses ${missing.join(" and ")}, which you did not write.` : null;
  }

  const DOES = {
    /** A new draft of the dashboard. */
    dashboard({ scope, blocks, say }) {
      const id = scope.split(":")[1];
      const next = assembled(boards.now(id), blocks);
      const why = unfit(next);
      if (why) throw new Error(why);
      say({ step: "propose_dashboard" });
      const { n, why: refused } = boards.propose(id, next);
      if (refused) throw new Error(refused);
      say({ dashboard: { id, n } });
    },

    /** The helper builder, filled in (`propose` in the server). */
    async helper({ home, blocks: [{ text }], say }) {
      const { kind, name, settings = {} } = read("the helper", text);
      const { entities } = await helpers.wouldBe(kind, { ...settings, name });
      const named = [settings.source, settings.switch, ...(settings.members ?? []), ...(settings.sources ?? [])];
      const missing = named.filter((id) => id && !home.entities.some((entity) => entity.id === id));
      if (missing.length) throw new Error(`these are not entities in the home: ${missing.join(", ")}`);
      // A helper that can't be worked out now, such as a line on a thermostat, is of no use.
      const shown = await helpers.answer("POST", `/api/helpers/${kind}/preview`, { ...settings, name });
      const why = shown?.body?.states?.at(-1)?.attributes.problem;
      if (why) {
        const numbers = home.entities.filter(({ capabilities: { kind: is, unit } }) => is === "sensor" && unit === "°C")
          .map((entity) => `- ${entity.id} (${entity.name}) in ${areaName(home, areaOf(home, entity))}`);
        throw new Error(`the helper would have no value: ${why}. Choose another entity, in the room the person ` +
          `named, and say which device it is. The temperatures are:\n${numbers.join("\n")}`);
      }
      say({ step: "propose_helper" });
      say({ helper: { kind, name, settings, entities } });
    },

    /** The canvas, with a flow on it (`propose_flow` and `suggested_flow` in the server). */
    async flow({ scope, blocks: [{ text }], say }) {
      const id = scope === "new-automation" ? null : scope.slice("automation:".length);
      const written = read("the flow", text);
      // The model often leaves out what it was not asked about, which would take it away. Whether
      // other flows can run this one goes with the trigger they run it by.
      const { description, mode, callable } = id ? (await automations.ask("flow.source", { id })).flow : {};
      const called = Object.values(written?.nodes ?? {}).some((node) => node?.trigger?.type === "called");
      const whole = written && typeof written === "object" && !Array.isArray(written)
        ? { description, mode, ...(called && { callable }), ...written } : written;
      const { ok, flow, problems = [] } = await automations.ask("flows.propose", { id, flow: whole });
      const errors = problems.filter(({ severity }) => severity !== "warning")
        .map(({ node, message }) => (node ? `\`${node}\`: ${message}` : message));
      if (!ok || errors.length) throw new Error(errors.length ? `that would not be saved: ${errors.join(" ")}` : "that is not a flow");
      say({ step: "propose_flow" });
      say({ flow });
    },

    /** New rooms and floors, which are kept at once, and rooms to ask about removing
        (`arrange` in the server). */
    rooms({ scope, blocks: [{ text }], say }) {
      say({ step: "edit_home" });
      const asked = rooms.arrange(read("the list of rooms", text), scope.split(":")[1]);
      if (asked.length) say({ confirm: asked });
    },

    /** Walls, openings and rooms on the plan being edited (`draw` in the server). */
    async plan({ scope, home, blocks: [{ text }], say, desk }) {
      const ops = read("the list of changes", text);
      const known = home.areas.map(({ id }) => id);
      const unknown = ops.find(({ op, area }) => op === "trace_area" && !known.includes(area));
      if (unknown) throw new Error(`there is no room \`${unknown.area}\`. The rooms are: ${known.join(", ")}`);
      desk.plan = await helpers.ask({ ask: "draw", plan: desk.plan, floor: scope.split(":")[1], ops });
      say({ step: "edit_floorplan" });
      say({ plan: desk.plan });
    },
  };

  /** Does what the blocks of an answer say. Throws what is wrong with them. */
  async function carryOut(kind, blocks, about) {
    const files = blocks.filter((block) => block.kind === "file" || block.kind === "edit");
    if (kind.endsWith("dashboard") && files.length) await DOES.dashboard({ ...about, blocks: files });
    for (const what of { helpers: ["helper"], automation: ["flow"], new_automation: ["flow"], plan: ["rooms", "plan"] }[kind] ?? []) {
      const found = blocks.filter((block) => block.kind === what);
      if (found.length && !about.done.has(what)) await DOES[what]({ ...about, blocks: found.slice(-1) });
      if (found.length) about.done.add(what);
    }
  }

  const past = (scope) => said.get(scope) ?? [];

  /** Ends a conversation, and the answer being written in it. */
  function forget(scope) {
    answering.get(scope)?.abort();
    said.delete(scope);
  }

  /** Answers with a stream, as Irori does. */
  function turn(snapshot, { scope, message, plan, attachment }) {
    const { home } = snapshot;
    const encoder = new TextEncoder();
    const stopping = new AbortController();
    answering.get(scope)?.abort();
    answering.set(scope, stopping);
    const body = new ReadableStream({
      async start(controller) {
        const say = (event) => {
          if (!stopping.signal.aborted) controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
        };
        let answer = "";
        const spoke = (words) => {
          answer += words;
          say({ delta: words });
        };
        const desk = { plan };
        const done = new Set();
        try {
          if (!relay) throw { said: NOT_READY };
          if (attachment) throw { said: "The model in this demo cannot read a picture or a PDF." };
          if (message.length > MOST.message) throw { said: "That message is too long." };
          const about = await subject(snapshot, scope, plan);
          if (!about) throw { said: "the conversation does not exist" };
          const building = about.kind.endsWith("dashboard");
          let again;
          for (let tried = 0; ; tried += 1) {
            const blocks = [];
            let raw = "";
            let shownAt = 0;
            const split = splitter(spoke, (block) => {
              if (!blocks.includes(block)) blocks.push(block);
              // The page draws a dashboard while it is written.
              if (!building || (block.open && Date.now() - shownAt < 250)) return;
              shownAt = Date.now();
              const files = blocks.filter(({ kind, path }) => kind === "file" && path !== "dashboard.json");
              if (!files.length) return;
              const bytes = blocks.reduce((sum, { text }) => sum + text.length, 0);
              say({ building: { files: files.map(({ path, text, open }) => [path, text, open]), bytes } });
            });
            await ask({
              kind: about.kind,
              message,
              about: about.about.slice(0, MOST.about),
              home: about.home.slice(0, MOST.home),
              turns: past(scope).slice(-MOST.turns)
                .map(({ role, body: words }) => ({ role, body: words.slice(0, MOST.turn) })),
              ...(again && { again }),
            }, stopping, (delta) => {
              raw += delta;
              split.push(delta);
            });
            split.finish();
            if (stopping.signal.aborted) return;
            if (!raw.trim()) throw { why: "model" };
            try {
              await carryOut(about.kind, blocks, { scope, home, say, desk, done });
              break;
            } catch (error) {
              // Stopped, or its dashboard was deleted: there is nothing to put right.
              if (stopping.signal.aborted) return;
              if (tried === TRIES) throw { said: `The assistant's suggestion could not be used: ${error.message}` };
              again = { answer: raw.slice(0, MOST.again), why: error.message.slice(0, MOST.turn) };
              if (answer.trim()) spoke("\n\n");
            }
          }
          if (!answer.trim()) spoke("Done.");
          said.set(scope, [...past(scope), { role: "user", body: message }, { role: "assistant", body: answer.trim() }]);
        } catch (error) {
          // Half an answer is not one: the page offers to ask again.
          say({ error: error?.said ?? SORRY[error?.why] ?? SORRY.model });
        } finally {
          say({ done: true });
          if (answering.get(scope) === stopping) answering.delete(scope);
          controller.close();
        }
      },
      cancel: () => stopping.abort(),
    });
    return new Response(body, { headers: { "content-type": "text/event-stream" } });
  }

  const json = (body) =>
    new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

  /** What Irori says of a model in the cloud, and of an assistant nobody set up
      (`crates/irori/src/assistant.rs`). */
  const MODEL = "Gemma 4 26B";
  const NOT_READY = "The assistant is not set up yet. An owner of the home sets it up in Settings.";
  const STATUS = {
    ready: !!relay,
    mode: "cloud",
    model: relay ? MODEL : null,
    detail: relay
      ? `Answers come from ${MODEL} at Cloudflare. What you ask leaves the house, and with it device names and states, your automations, the floorplan, Irori's settings and lines of its log.`
      : NOT_READY,
    credential: relay ? "set" : "missing",
    local_tag: "",
    library: "",
    library_index: "",
    ollama: "missing",
    preset: "custom",
    base_url: "",
    cloud_model: relay ? MODEL : "",
    cloud: true,
    connections: relay ? [{ id: "cloud", ready: true, model: MODEL, detail: "", cloud: true, efforts: [] }] : [],
  };

  /** The answer to a request about the assistant, or null for one the demo refuses. */
  async function answer(request, path, snapshot) {
    if (request.method === "GET" && path === "/api/assistant") return json(STATUS);
    if (request.method === "POST" && path === "/api/assistant/turns") {
      return turn(snapshot, await request.json());
    }
    const about = /^\/api\/assistant\/(transcript|turns)\/([^/]+)(\/stop)?$/.exec(path);
    if (!about) return null;
    const scope = decodeURIComponent(about[2]);
    switch (`${request.method} ${about[1]}${about[3] ?? ""}`) {
      case "GET transcript":
        return json({ turns: past(scope), pending: null, context: null });
      case "DELETE transcript":
        forget(scope);
        return new Response(null, { status: 204 });
      case "POST turns/stop":
        answering.get(scope)?.abort();
        return new Response(null, { status: 204 });
      // Nothing is ever answered while the page isn't there.
      case "GET turns":
        return new Response('data: {"done":true}\n\n', { headers: { "content-type": "text/event-stream" } });
      default:
        return null;
    }
  }

  return { answer, forget };
};
