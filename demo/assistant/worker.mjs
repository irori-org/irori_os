// The relay between "Try Irori" and a model on Cloudflare Workers AI.
//
// It also serves the demo's own files where it is published with them (`wrangler.jsonc`).
//
// The demo is a static page, so it can't hold a key: this Worker has the model instead, and
// decides how much of it a visitor gets. It keeps two counts for each day: how often one
// visitor asked, and how often everybody did. When either is used up it answers 429, and the
// page says so.
//
// It also keeps what the answers cost, in Cloudflare's Neurons. The most an answer could cost is
// taken off the day's allowance before the model is asked, and what it didn't use is given back.
//
// It writes down no question and no answer. A visitor is counted under a hash of their network
// address, with a salt that is thrown away with the counts when the day ends.

/** The most of each thing it takes, in characters. They bound what one question can cost. */
const MOST = { body: 200_000, message: 4_000, home: 90_000, about: 100, turn: 1_200, turns: 6, again: 60_000 };

const EVERYWHERE = `You are the assistant in Irori, home automation software that runs on a small
computer at home. The person is trying Irori out with a made-up home. If the question is about
something other than this home or Irori, say in one sentence that you only answer about the home.
Keep answers short and plain. Put every value or state in backticks, like \`on\` or \`21.5 °C\`,
and use **bold** for a device's name. Answer in the language of the question.`;

const READING = `Answer questions about the home from what is below only. If it is not there, say you
cannot see it. When a question is about the whole home, check every room: a house is locked only
when all its locks, doors and the garage are. You can read the devices, but you cannot change them
or any setting. If you are asked to, say so, and say on which page it is done.`;

const FILES = `Say in one short sentence what you are making or changing. Then write files, each between a
line \`\`\`file:<path> and a line \`\`\`. The person watches the page appear on their screen as you write,
and the files are not shown in the chat, so never mention code, files or JSON to them. Write no
other code blocks. Nothing is saved until the person presses Save. Follow the guide below exactly,
except that the description is \`dashboard.json\` in place of \`dashboard.toml\`: a JSON object with
name, description, icon, theme, entities and control. Leave out bridge and people. Use only
entities in the list. No inline scripts and nothing from the internet. Always keep one visible
button with the attribute \`data-irori-ask\`, drawn in the page's own style.`;

/** How the model writes a flow (`FLOW_GRAMMAR` in `crates/irori/src/assistant.rs`). */
const FLOW = `Say in one or two sentences what it will do or what you changed, and that nothing is saved until
they press Save, and Discard throws it away. Then write the whole flow in one block, which is not
shown in the chat, so never mention JSON, flows or nodes to them:
\`\`\`flow
{"id": "night_light", "name": "Night light", "nodes": {"moves": {"type": "trigger", "trigger": {"type": "state", "entity": "binary_sensor.x", "to": true}}, "light_on": {"type": "call", "service": "light.turn_on", "entity": "light.x", "data": {"brightness_pct": 30}}}, "wires": [["moves", "light_on"]]}
\`\`\`
Leave out layout, groups and enabled. "mode" is what happens when it is triggered while already
running: "single" ignores the new trigger, "restart" starts over, {"type":"queued","max":10} runs it
afterwards, and {"type":"parallel","max":10} runs both. To take the description away, write
"description": null. Never put a \`code\` in a call. Use only entities listed below, by
their exact ids. Node ids are lower case words joined with _.
A node is one of: {"type":"trigger","trigger":{...}}; {"type":"gate","condition":{...}};
{"type":"switch","cases":[...]};
{"type":"call","service":"light.turn_on","entity":"light.hall","data":{"brightness_pct":60}};
{"type":"set","name":"level","expr":"num('sensor.lux')"}; {"type":"delay","for":"5s"};
{"type":"wait","until":{"type":"state","entity":"binary_sensor.motion","is":false,"for":"2m"},"timeout":"10m"};
{"type":"join","mode":"all","timeout":"1m"}; {"type":"stop"}.
Wires are ["from", "to"] or ["from:yes", "to"]. A gate's ports are yes and no, a wait's are matched and
timeout, a call's are out and error, and a switch's are case_1, case_2, and else. From without a port
means out. Nothing is wired into a trigger.
A trigger is {"type":"state","entity":"binary_sensor.motion","to":true}, {"type":"time","at":"07:00"},
{"type":"sun","event":"sunset","offset":"-30m"}, or {"type":"startup"}. On a number, a state trigger
takes "above" or "below" in place of "to". A condition is
{"type":"expr","expr":"num('sensor.lux') < 30"} or
{"type":"state","entity":"binary_sensor.motion","is":true}. A lock is "locked" or "unlocked" and a cover
"open" or "closed"; a light, a switch and a binary sensor are true or false. A number in a call may be
worked out: {"brightness_pct":{"expr":"var('level')"}}.`;

/** What the model is told for each kind of conversation, the longest its answer may be in
    tokens, and how many questions it counts as. `demo/chat.js` names the kind. */
const KINDS = {
  home: { rules: READING, answer: 500, counts: 1 },
  helpers: {
    rules: `The person is in Irori's helper builder, making a helper: a value Irori keeps itself, or one it
works out from other entities. Choose the kind and its settings for what they describe, with the
entities below by their exact ids. A reading comes from a sensor: a thermostat, a light or a player
is not a number. Say in one or two sentences what it will do, and that they can
change anything before they press Create. Then fill in the builder with one block, which is not
shown in the chat, so never mention JSON:
\`\`\`helper
{"kind": "thresholds", "name": "Too warm", "settings": {"source": "sensor.x", "above": 26}}
\`\`\`
\`settings\` has everything but the name. Never say a helper has been made. If a helper cannot do
what they ask, say so, suggest the nearest one, and write no block.`,
    answer: 700,
    counts: 1,
  },
  automation: {
    rules: `The person is asking about one automation of the home. Below are its logic, the current value of
every entity it reads or acts on, its last run, and what is wrong with it. Answer from those. To say
what would happen now, walk the logic from the trigger with the current values, and name the check
that decides it. To say why a run did not do something, follow the last run's steps and name the one
where it stopped. Only when the person asks for a change, make it in this answer, and keep the
flow's id, name, description, mode and everything else they did not ask about.
${FLOW}`,
    answer: 3_000,
    counts: 1,
  },
  new_automation: {
    rules: `The person is making a new automation in the editor and has not saved anything. Write it now, in this
answer, and ask what they want only if you cannot tell. Give it a short name; any id will do.
${FLOW}`,
    answer: 3_000,
    counts: 1,
  },
  plan: {
    rules: `${READING}
The person is on the Floorplan page, and you can draw on the floor below. When asked to, do it in
this answer, without asking first: they can undo it. A new room needs both blocks below. Say in a
few words what you drew and where, and that it is saved when they press Save. Then write one block,
which is not shown in the chat, so never mention JSON:
\`\`\`plan
[{"op":"add_wall","from":[0,0],"to":[400,0]}, {"op":"trace_area","area":"study","points":[[0,0],[400,0],[400,300],[0,300]]}]
\`\`\`
The changes are: add_wall (from, to, thickness optional); add_opening (wall, kind door or window, at:
centimetres along the wall to the middle of the opening, width, side left or right, hinge near or
far); trace_area (area: the id of a room, points: at least three corners); remove_wall (wall);
remove_opening (wall, opening); remove_area (area). Whole centimetres, x right and y down: a room 4 m
by 3 m is 400 by 300. Walls and openings are numbered from 1 as listed, and new walls are numbered
on from the last. For a door to a new room, add the wall that the two rooms share first, and put the
door in it. Draw a room as walls that share their corners exactly, and trace it on the same
corners. Draw beside what is there, not over it. You cannot move devices.
A room has to exist before it is traced. To add rooms or floors, write this block before the plan
block:
\`\`\`rooms
[{"op":"add_area","name":"Study"}]
\`\`\`
A new room's id is its name in lower case with _ for spaces: study. Only when asked for a floor, the
block also takes {"op":"add_floor","name":"Upstairs","level":1}. It takes
{"op":"remove_area","area":"study"} and {"op":"remove_floor","floor":"attic"}, only when the person
plainly asked: they are then asked to confirm.`,
    answer: 2_000,
    counts: 1,
  },
  new_dashboard: {
    rules: `The person is making a new dashboard: a web page that shows and controls part of the home. Make it
now, in this answer, without asking first. Write \`index.html\` first, with its <style> block at the top
and then every card, button and label in the page itself; then \`app.js\`, only to fill in values and
handle presses; then \`dashboard.json\`, with a short name of its own (never "Dashboard"), one sentence
of description, and an icon as SVG path data. Make it look finished: cards, room, clear type, colours
that work in light and dark, and a layout that fits a phone and a tablet. Keep it under 300 lines.
${FILES}`,
    answer: 9_000,
    counts: 4,
  },
  dashboard: {
    rules: `The person is looking at one of their dashboards: a web page that shows and controls part of the home.
It is below, as it is on their screen now. Make the change they ask for in this answer, and change
nothing else. Never say a change is made without writing it.
${FILES}
To change a file, write only the parts that change, between a line \`\`\`edit:<path> and a line \`\`\`:
\`\`\`edit:style.css
<<<<
the lines as they are now, copied exactly, enough of them to be found only once
====
the lines as they should be
>>>>
\`\`\`
One block takes several such changes. Use \`\`\`file:<path> only for a new file, or when most of a file
changes. If the page needs an entity that \`entities\` or \`control\` does not allow, change
dashboard.json too, by writing all of it.`,
    answer: 6_000,
    counts: 4,
  },
};

export default {
  async fetch(request, env, context) {
    const here = new URL(request.url);
    // Only what Cloudflare found no file for, and didn't take for a visit to a page, comes here.
    if (env.ASSETS && here.pathname !== "/demo/ask") return env.ASSETS.fetch(request);
    const origin = request.headers.get("origin");
    const allowed = [here.origin, ...env.ALLOWED_ORIGINS.split(",").map((one) => one.trim())];
    // Another site's page can't use it from a browser. What isn't a browser can say anything
    // here, which is what the counts are for.
    if (!origin || !allowed.includes(origin)) return refuse(403, "origin");
    const cors = {
      "access-control-allow-origin": origin,
      "access-control-allow-methods": "POST",
      "access-control-allow-headers": "content-type",
      "access-control-max-age": "86400",
      vary: "origin",
    };
    if (request.method === "OPTIONS") return new Response(null, { status: 204, headers: cors });
    if (request.method !== "POST") return refuse(405, "method", cors);

    const visitor = network(request.headers.get("cf-connecting-ip") ?? "");
    // Too many at once. This comes first, so a flood doesn't reach the counter.
    if (env.BURST && !(await env.BURST.limit({ key: visitor })).success) return refuse(429, "model", cors);

    const asked = read(await text(request));
    if (!asked) return refuse(400, "question", cors);
    const kind = KINDS[asked.kind];
    const said = messages(asked);

    const counter = env.COUNTER.get(env.COUNTER.idFromName("all"));
    const count = async (body) =>
      (await counter.fetch("https://counter/", { method: "POST", body: JSON.stringify(body) })).json();
    // A token is at least one byte, in any language: text never has more tokens than bytes.
    const bytes = said.reduce((sum, { content }) => sum + new TextEncoder().encode(content).length, 0);
    const most = neurons(env, bytes, kind.answer);
    const { refused, date } = await count({ visitor, counts: kind.counts, neurons: most });
    if (refused) return refuse(429, refused, cors);

    try {
      const answer = await env.AI.run(env.MODEL, {
        messages: said,
        stream: true,
        stream_options: { include_usage: true },
        max_completion_tokens: kind.answer,
        temperature: 0.3,
        // Thinking costs as much as answering.
        chat_template_kwargs: { enable_thinking: false },
      });
      const { readable, writable } = new TransformStream();
      // It goes on after this returns, and for a while after a visitor has left.
      const passed = pass(answer, writable).then((usage) =>
        usage && count({ date, back: most - neurons(env, usage.prompt_tokens, usage.completion_tokens) }));
      context?.waitUntil(passed);
      return new Response(readable, {
        headers: { ...cors, "content-type": "text/event-stream", "cache-control": "no-store" },
      });
    } catch (error) {
      // Nothing was answered, so it isn't one of the visitor's questions either.
      await count({ date, back: most, visitor, counts: kind.counts }).catch(() => {});
      // 3036: the account's free allowance for the day is used up.
      return refuse(503, String(error?.message).includes("3036") ? "day" : "model", cors);
    }
  },
};

function refuse(status, error, headers = {}) {
  return Response.json({ error }, { status, headers });
}

/** What so many tokens cost. */
function neurons(env, input, output) {
  return (input * Number(env.NEURONS_IN) + output * Number(env.NEURONS_OUT)) / 1_000_000;
}

/** A request's body, or null when it is longer than any question. It stops reading there. */
async function text(request) {
  // A character of a string is at most three bytes.
  const most = 3 * MOST.body;
  if (Number(request.headers.get("content-length")) > most) return null;
  const decoder = new TextDecoder();
  let body = "";
  let length = 0;
  for await (const chunk of request.body ?? []) {
    length += chunk.length;
    if (length > most) return null;
    body += decoder.decode(chunk, { stream: true });
  }
  return body + decoder.decode();
}

/** The question in a request's body, or null when it isn't one the demo's page would send. */
function read(body) {
  if (body === null || body.length > MOST.body) return null;
  let asked;
  try {
    asked = JSON.parse(body);
  } catch {
    return null;
  }
  const text = (value, most) => typeof value === "string" && value.length <= most;
  const { kind, message, home, about, turns, again } = asked ?? {};
  if (typeof kind !== "string" || !Object.hasOwn(KINDS, kind)) return null;
  if (!text(message, MOST.message) || !message.trim()) return null;
  if (!text(home, MOST.home) || !text(about, MOST.about)) return null;
  if (again !== undefined && !(text(again?.answer, MOST.again) && text(again?.why, MOST.turn))) return null;
  if (!Array.isArray(turns) || turns.length > MOST.turns) return null;
  const said = ({ role, body: words } = {}) =>
    (role === "user" || role === "assistant") && text(words, MOST.turn);
  return turns.every((turn) => said(turn ?? undefined)) ? asked : null;
}

function messages({ kind, message, home, about, turns, again }) {
  return [
    { role: "system", content: `${EVERYWHERE}\n\n${KINDS[kind].rules}\n\nThe person is looking at: ${about}\n\n${home}` },
    ...turns.map(({ role, body }) => ({ role, content: body })),
    { role: "user", content: message },
    // What it wrote last could not be used, so it is asked to put it right.
    ...(again
      ? [
          { role: "assistant", content: again.answer },
          { role: "user", content: `That could not be used, and nothing was changed: ${again.why}\nPut it right. Write every block again in full, with at most one short sentence before them.` },
        ]
      : []),
  ];
}

/** Who counts as one visitor. A home has a whole /64 of IPv6 addresses to itself. */
export function network(address) {
  if (!address.includes(":")) return address;
  const [head, tail] = address.toLowerCase().split("::");
  const before = head ? head.split(":") : [];
  const after = tail ? tail.split(":") : [];
  const gap = tail === undefined ? 0 : 8 - before.length - after.length;
  const groups = [...before, ...Array(Math.max(0, gap)).fill("0"), ...after];
  return groups.slice(0, 4).map((group) => group.replace(/^0+(?=.)/, "")).join(":");
}

/** Passes the model's own stream on as what the page reads: `delta`s, then `done` or `error`.
    Answers how many tokens it took, or null when the model didn't say. When a visitor stops
    listening it reads on to the end, because only the end says what the answer cost. */
async function pass(answer, writable) {
  const encoder = new TextEncoder();
  const writer = writable.getWriter();
  // Fails once nobody listens.
  const say = (event) => writer.write(encoder.encode(`data: ${JSON.stringify(event)}\n\n`)).catch(() => {});
  const decoder = new TextDecoder();
  let rest = "";
  let finished = false;
  let usage;
  const line = async (text) => {
    if (finished || !text.startsWith("data:")) return;
    const data = text.slice(5).trim();
    if (data === "[DONE]") {
      finished = true;
      return;
    }
    let event;
    try {
      event = JSON.parse(data);
    } catch {
      return;
    }
    usage = event.usage ?? usage;
    // Newer models answer as OpenAI's do, older ones with `response`.
    const delta = event.choices?.[0]?.delta?.content ?? event.response;
    if (typeof delta === "string" && delta) await say({ delta });
  };
  try {
    for await (const chunk of answer) {
      rest += decoder.decode(chunk, { stream: true });
      const lines = rest.split(/\r?\n/);
      rest = lines.pop();
      for (const text of lines) await line(text);
    }
    await line(rest);
  } catch {
    // It broke off, which is said below.
  }
  const known = finished && Number.isFinite(usage?.prompt_tokens) && Number.isFinite(usage.completion_tokens);
  // Not waited for: what the answer cost is written down whether or not anybody reads the end.
  say(finished ? { done: true } : { error: "model" });
  writer.close().catch(() => {});
  return known ? usage : null;
}

/** The counts of one day, all in one place, so two questions at once can't both be the last. */
export class Counter {
  constructor(state, env) {
    this.storage = state.storage;
    this.env = env;
  }

  /** Where a visitor's count is kept on one day. */
  async key({ salt }, visitor) {
    const bytes = new TextEncoder().encode(`${salt}/${visitor}`);
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    return `visitor/${[...hash.slice(0, 16)].map((byte) => byte.toString(16).padStart(2, "0")).join("")}`;
  }

  async fetch(request) {
    const { visitor, counts, neurons, date: asked, back } = await request.json();
    // The day changes when Cloudflare's own allowance does, at 00:00 UTC.
    const date = new Date().toISOString().slice(0, 10);
    let day = await this.storage.get("day");
    if (back !== undefined) {
      // An answer that ends after midnight was paid for from the day before.
      if (day?.date !== asked) return Response.json({});
      const given = { day: { ...day, neurons: day.neurons - back } };
      // With `counts`, the question is given back too.
      if (counts) {
        const key = await this.key(day, visitor);
        given.day.total -= counts;
        given[key] = (await this.storage.get(key)) - counts;
      }
      await this.storage.put(given);
      return Response.json({});
    }
    if (day?.date !== date) {
      await this.storage.deleteAll();
      day = { date, salt: crypto.randomUUID(), total: 0, neurons: 0 };
    }
    const spent = (day.neurons ?? 0) + neurons;
    const key = await this.key(day, visitor);
    const before = (await this.storage.get(key)) ?? 0;
    if (before + counts > Number(this.env.VISITOR_LIMIT)) return Response.json({ refused: "visitor" });
    if (day.total + counts > Number(this.env.DAY_LIMIT)) return Response.json({ refused: "day" });
    // What isn't a number arrives as null.
    if (typeof neurons !== "number" || !(spent <= Number(this.env.DAY_NEURONS))) return Response.json({ refused: "day" });
    await this.storage.put({ day: { ...day, total: day.total + counts, neurons: spent }, [key]: before + counts });
    return Response.json({ refused: null, date });
  }
}
