// The relay between "Try Irori" and a model on Cloudflare Workers AI.
//
// The demo is a static page, so it can't hold a key: this Worker has the model instead, and
// decides how much of it a visitor gets. It keeps two counts for each day: how often one
// visitor asked, and how often everybody did. When either is used up it answers 429, and the
// page answers without a model.
//
// It writes down no question and no answer. A visitor is counted under a hash of their network
// address, with a salt that is thrown away with the counts when the day ends.

/** The most of each thing it takes, in characters. They bound what one question can cost. */
const MOST = { body: 40_000, message: 500, home: 12_000, about: 100, turn: 1_200, turns: 6 };
/** The longest answer, in tokens. */
const ANSWER = 400;

const RULES = `You are the assistant in the public demo of Irori, home automation software that
runs on a small computer at home. The home below is made up, and so are its devices.
Answer questions about this home from the list below only. If it is not there, say you cannot see
it. When a question is about the whole home, check every room: a house is locked only when all its
locks, doors and the garage are. You can read the devices, but you cannot change them. If you are
asked to, say so and tell the person to use the buttons in the demo. If the question is about something other than this home or Irori, say in one sentence that
you only answer about the demo home. Keep answers short and plain. Put every value or state in
backticks, like \`on\` or \`21.5 °C\`, and use **bold** for a device's name. Answer in the language
of the question.`;

export default {
  async fetch(request, env) {
    const origin = request.headers.get("origin");
    const allowed = env.ALLOWED_ORIGINS.split(",").map((one) => one.trim());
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

    const asked = read(await request.text());
    if (!asked) return refuse(400, "question", cors);

    const visitor = network(request.headers.get("cf-connecting-ip") ?? "");
    const counter = env.COUNTER.get(env.COUNTER.idFromName("all"));
    const counted = await counter.fetch("https://counter/", { method: "POST", body: visitor });
    const { refused } = await counted.json();
    if (refused) return refuse(429, refused, cors);

    try {
      const answer = await env.AI.run(env.MODEL, {
        messages: messages(asked),
        stream: true,
        max_completion_tokens: ANSWER,
        temperature: 0.3,
        // Thinking costs as much as answering, and these answers are short.
        chat_template_kwargs: { enable_thinking: false },
      });
      return new Response(answer.pipeThrough(plain()), {
        headers: { ...cors, "content-type": "text/event-stream", "cache-control": "no-store" },
      });
    } catch (error) {
      // 3036: the account's free allowance for the day is used up.
      return refuse(503, String(error?.message).includes("3036") ? "day" : "model", cors);
    }
  },
};

function refuse(status, error, headers = {}) {
  return Response.json({ error }, { status, headers });
}

/** The question in a request's body, or null when it isn't one the demo's page would send. */
function read(body) {
  if (body.length > MOST.body) return null;
  let asked;
  try {
    asked = JSON.parse(body);
  } catch {
    return null;
  }
  const text = (value, most) => typeof value === "string" && value.length <= most;
  const { message, home, about, turns } = asked ?? {};
  if (!text(message, MOST.message) || !message.trim()) return null;
  if (!text(home, MOST.home) || !text(about, MOST.about)) return null;
  if (!Array.isArray(turns) || turns.length > MOST.turns) return null;
  const said = ({ role, body: words } = {}) =>
    (role === "user" || role === "assistant") && text(words, MOST.turn);
  return turns.every((turn) => said(turn ?? undefined)) ? asked : null;
}

function messages({ message, home, about, turns }) {
  return [
    { role: "system", content: `${RULES}\n\nThe visitor is looking at: ${about}\n\n${home}` },
    ...turns.map(({ role, body }) => ({ role, content: body })),
    { role: "user", content: message },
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

/** Turns the model's own stream into what the page reads: `delta`s, then `done` or `error`. */
function plain() {
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  let rest = "";
  let finished = false;
  const say = (controller, event) =>
    controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
  const line = (text, controller) => {
    if (finished || !text.startsWith("data:")) return;
    const data = text.slice(5).trim();
    if (data === "[DONE]") {
      finished = true;
      say(controller, { done: true });
      return;
    }
    let event;
    try {
      event = JSON.parse(data);
    } catch {
      return;
    }
    // Newer models answer as OpenAI's do, older ones with `response`.
    const delta = event.choices?.[0]?.delta?.content ?? event.response;
    if (typeof delta === "string" && delta) say(controller, { delta });
  };
  return new TransformStream({
    transform(chunk, controller) {
      rest += decoder.decode(chunk, { stream: true });
      const lines = rest.split(/\r?\n/);
      rest = lines.pop();
      for (const text of lines) line(text, controller);
    },
    flush(controller) {
      line(rest, controller);
      if (!finished) say(controller, { error: "model" });
    },
  });
}

/** The counts of one day, all in one place, so two questions at once can't both be the last. */
export class Counter {
  constructor(state, env) {
    this.storage = state.storage;
    this.env = env;
  }

  async fetch(request) {
    const visitor = await request.text();
    // The day changes when Cloudflare's own allowance does, at 00:00 UTC.
    const date = new Date().toISOString().slice(0, 10);
    let day = await this.storage.get("day");
    if (day?.date !== date) {
      await this.storage.deleteAll();
      day = { date, salt: crypto.randomUUID(), total: 0 };
    }
    const bytes = new TextEncoder().encode(`${day.salt}/${visitor}`);
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    const key = `visitor/${[...hash.slice(0, 16)].map((byte) => byte.toString(16).padStart(2, "0")).join("")}`;
    const before = (await this.storage.get(key)) ?? 0;
    if (before >= Number(this.env.VISITOR_LIMIT)) return Response.json({ refused: "visitor" });
    if (day.total >= Number(this.env.DAY_LIMIT)) return Response.json({ refused: "day" });
    await this.storage.put({ day: { ...day, total: day.total + 1 }, [key]: before + 1 });
    return Response.json({ refused: null });
  }
}
