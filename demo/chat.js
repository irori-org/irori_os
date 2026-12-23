// "Try Irori": the assistant's side of the faked server.
//
// The chat is the page's own. Questions about the home and its devices go to a relay
// (`assistant/worker.mjs`), which has the model and a limit on how often it is asked. That is
// the only thing in the demo that leaves the browser, and every chat opens by saying so. When
// the relay has no answer to give, this gives one without a model.
//
// `fake.js` uses this when the demo was built with a relay's address. Without one there is no
// assistant.
const demoChat = (relay, send) => {
  "use strict";

  /** What the relay takes, in characters (`MOST` in `assistant/worker.mjs`). */
  const MOST = { message: 500, home: 12_000, about: 100, turn: 1_200, turns: 6 };
  /** How long the relay may take to begin an answer. */
  const PATIENCE = 30_000;

  const HELLO =
    "Your question and the state of this made-up home are sent to a model hosted by Cloudflare. "
    + "Don't include personal information. In your own Irori you choose the model, and it can "
    + "run at home. Each visitor has a limited number of questions a day.";
  const FOR_HOME =
    "Ask about this demo home, for example \u201cWhich lights are on?\u201d or \u201cIs the house locked?\u201d.";
  const FOR_DEVICE =
    "Ask about this device, for example \u201cWhat changed today?\u201d.";
  const ELSEWHERE =
    "In the demo, the assistant only answers questions about the home and its devices. In your "
    + "own Irori it also helps here. To try it, open a device and select **Ask**.";
  const SORRY = {
    visitor: "You have used your questions for today.",
    day: "The demo's questions for today are used up.",
    model: "The model is not available now.",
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
        return `${value.current_temperature} °C, set to ${value.target_temperature ?? "nothing"} °C, mode ${mode}`;
      }
      case "media_player":
        return value.title ? `${value.state}, ${value.title}` : value.state;
      case "vacuum":
        return value.activity;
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
  function oneDevice(home, device, dayOf) {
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

  /** What a conversation is about, or null when the demo has no answers there. */
  function subject(home, scope, dayOf) {
    const now = `It is ${new Date().toLocaleString("en-GB", { weekday: "long", hour: "2-digit", minute: "2-digit" })}.\n\n`;
    const [kind, id] = scope.split(":");
    if (kind === "device") {
      const device = home.devices.find((one) => one.id === id);
      return device ? { about: device.name, home: now + oneDevice(home, device, dayOf) } : null;
    }
    if (kind === "general" || kind === "floorplan") {
      return { about: "the whole home", home: now + everything(home) };
    }
    return null;
  }

  /** The answer without a model: the home in a few lines. */
  function withoutModel(home, why) {
    const of = (kind) => home.entities.filter(({ id, entity_category }) => !entity_category && id.startsWith(`${kind}.`));
    const value = (entity) => stateOf(home, entity)?.state;
    const list = (entities) => entities.map((entity) => `**${nameOf(home, entity)}**`).join(", ");
    const lit = of("light").filter((light) => value(light)?.on);
    const undone = [
      ...of("lock").filter((lock) => value(lock)?.state !== "locked"),
      ...of("binary_sensor").filter((sensor) =>
        ["door", "window", "opening"].includes(sensor.capabilities.device_class) && value(sensor)?.on),
      ...of("cover").filter((cover) => cover.capabilities.device_class === "garage" && value(cover)?.state !== "closed"),
    ];
    return [
      `${SORRY[why] ?? SORRY.model} This is the home now, without a model:`,
      "",
      lit.length ? `- Lights on: ${list(lit)}` : "- All lights are `off`.",
      undone.length ? `- Open or unlocked: ${list(undone)}` : "- Everything is `closed` and `locked`.",
      ...of("climate").map((one) => `- **${nameOf(home, one)}**: \`${value(one)?.current_temperature} °C\``),
      "",
      "Every device's page has its state and its last day.",
    ].join("\n");
  }

  // --- A question and its answer ------------------------------------------------------------------

  /** Asks the relay, and gives each piece of the answer to `heard`. Throws `{ why }` when there
      is no answer. */
  async function ask(question, signal, heard) {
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

  const past = (scope) => said.get(scope) ?? [];

  /** Answers with a stream, as Irori does. */
  function turn(home, dayOf, { scope, message }) {
    const encoder = new TextEncoder();
    const stopping = new AbortController();
    answering.set(scope, stopping);
    const about = subject(home, scope, dayOf);
    const body = new ReadableStream({
      async start(controller) {
        const say = (event) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
        let answer = "";
        const heard = (delta) => {
          clearTimeout(waiting);
          answer += delta;
          say({ delta });
        };
        let late = false;
        const waiting = setTimeout(() => {
          late = true;
          stopping.abort();
        }, PATIENCE);
        try {
          if (!about) {
            heard(ELSEWHERE);
          } else if (message.length > MOST.message) {
            heard(`In the demo, a question can have at most ${MOST.message} characters.`);
          } else {
            await ask({
              message,
              about: about.about.slice(0, MOST.about),
              home: about.home.slice(0, MOST.home),
              turns: past(scope).slice(-MOST.turns)
                .map(({ role, body: words }) => ({ role, body: words.slice(0, MOST.turn) })),
            }, stopping.signal, heard);
            if (!answer.trim()) throw { why: "model" };
          }
        } catch (error) {
          // Half an answer is not one: the page offers to ask again.
          if (answer.trim() && !stopping.signal.aborted) {
            say({ error: "The answer was interrupted." });
            answer = "";
            return;
          }
          if (!stopping.signal.aborted || late) heard(withoutModel(home, error?.why));
        } finally {
          clearTimeout(waiting);
          if (answering.get(scope) === stopping) answering.delete(scope);
          const kept = answer.trim() && (!stopping.signal.aborted || late);
          if (kept) {
            said.set(scope, [...past(scope), { role: "user", body: message }, { role: "assistant", body: answer }]);
          }
          say({ done: true });
          controller.close();
        }
      },
      cancel: () => stopping.abort(),
    });
    return new Response(body, { headers: { "content-type": "text/event-stream" } });
  }

  const json = (body) =>
    new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

  /** What Irori says of a model in the cloud that is ready. */
  const MODEL = "Gemma 4 26B";
  const STATUS = {
    ready: true,
    mode: "cloud",
    model: MODEL,
    detail: "A model hosted by Cloudflare answers in the demo. It cannot be changed here.",
    credential: "set",
    local_tag: "",
    library: "",
    library_index: "",
    ollama: "missing",
    preset: "custom",
    base_url: "",
    cloud_model: MODEL,
    cloud: true,
    connections: [{ id: "cloud", ready: true, model: MODEL, detail: "", cloud: true, efforts: [] }],
  };

  /** The answer to a request about the assistant, or null for one the demo refuses. `dayOf`
      gives an entity's last day. */
  return async function answer(request, path, home, dayOf) {
    if (request.method === "GET" && path === "/api/assistant") return json(STATUS);
    if (request.method === "POST" && path === "/api/assistant/turns") {
      return turn(home, dayOf, await request.json());
    }
    const about = /^\/api\/assistant\/(transcript|turns)\/([^/]+)(\/stop)?$/.exec(path);
    if (!about) return null;
    const scope = decodeURIComponent(about[2]);
    switch (`${request.method} ${about[1]}${about[3] ?? ""}`) {
      case "GET transcript": {
        const about = scope.startsWith("device:") ? FOR_DEVICE : FOR_HOME;
        const hello = subject(home, scope, () => []) ? `${about}\n\n${HELLO}` : ELSEWHERE;
        return json({ turns: [{ role: "assistant", body: hello }, ...past(scope)], pending: null, context: null });
      }
      case "DELETE transcript":
        answering.get(scope)?.abort();
        said.delete(scope);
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
  };
};
