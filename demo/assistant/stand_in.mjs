// Runs the relay on this machine with a pretend model, so the demo's assistant can be tried and
// tested without an account and without sending anything anywhere:
//
//     node demo/assistant/stand_in.mjs [port]
//
// The pretend model understands nothing: it repeats the lines of the home that share a word
// with the question, or says what it was given to say.

import { createServer } from "node:http";
import { Readable } from "node:stream";
import { pathToFileURL } from "node:url";

import relay, { Counter } from "./worker.mjs";

const wait = (ms) => new Promise((done) => setTimeout(done, ms));

/** How many of `words` a line has. */
const shared = (line, words) => words.filter((word) => line.toLowerCase().includes(word)).length;

/** `asked` gets what each call was given. `answers` are what it says first, in order. `usage` is what each
    is said to have cost. */
export function pretendModel({
  pause = 0,
  asked = [],
  answers = [],
  usage = { prompt_tokens: 1_000, completion_tokens: 100 },
} = {}) {
  const next = [...answers];
  return {
    async run(model, input) {
      asked.push({ model, input });
      const question = input.messages.at(-1).content.toLowerCase();
      const words = question.split(/[^\p{L}\p{N}]+/u).filter((word) => word.length > 3);
      const lines = input.messages[0].content
        .split("\n")
        .filter((line) => line.startsWith("- ") && shared(line, words))
        .sort((a, b) => shared(b, words) - shared(a, words));
      const answer = next.length ? next.shift() : lines.length
        ? `The pretend model found this:\n\n${lines.slice(0, 6).join("\n")}`
        : "The pretend model found nothing about that in the home.";
      const parts = answer.match(/\s*\S+\s*$|\s*\S+/g).map((content) => ({ choices: [{ delta: { content } }] }));
      const encoder = new TextEncoder();
      return new ReadableStream({
        async pull(controller) {
          await wait(pause);
          const part = parts.shift();
          const end = `${JSON.stringify({ choices: [], usage })}\n\ndata: [DONE]`;
          controller.enqueue(encoder.encode(`data: ${part ? JSON.stringify(part) : end}\n\n`));
          if (!part) controller.close();
        },
      });
    },
  };
}

/** What Cloudflare gives the relay, in memory. */
export function pretendCloudflare(settings = {}) {
  const env = {
    AI: pretendModel(),
    MODEL: "pretend",
    NEURONS_IN: "10000",
    NEURONS_OUT: "30000",
    DAY_NEURONS: "9000",
    ALLOWED_ORIGINS: "https://try.example",
    VISITOR_LIMIT: "10",
    DAY_LIMIT: "200",
    ...settings,
  };
  const kept = new Map();
  const storage = {
    get: async (key) => structuredClone(kept.get(key)),
    put: async (entries) => {
      for (const [key, value] of Object.entries(entries)) kept.set(key, structuredClone(value));
    },
    deleteAll: async () => kept.clear(),
  };
  const counter = new Counter({ storage }, env);
  env.COUNTER = {
    idFromName: (name) => name,
    get: () => ({ fetch: (url, init) => counter.fetch(new Request(url, init)) }),
  };
  return { env, kept };
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const port = Number(process.argv[2] ?? 8571);
  const { env } = pretendCloudflare({
    AI: pretendModel({ pause: 40 }),
    ALLOWED_ORIGINS: "http://127.0.0.1:8570,http://localhost:8570",
    VISITOR_LIMIT: process.env.VISITOR_LIMIT ?? "10",
  });
  createServer(async (incoming, outgoing) => {
    const { method, url, headers } = incoming;
    const answer = await relay.fetch(
      new Request(new URL(url, `http://127.0.0.1:${port}`), {
        method,
        headers: { ...headers, "cf-connecting-ip": "127.0.0.1" },
        ...(method === "POST" && { body: Readable.toWeb(incoming), duplex: "half" }),
      }),
      env,
    );
    outgoing.writeHead(answer.status, Object.fromEntries(answer.headers));
    if (!answer.body) return outgoing.end();
    const body = Readable.fromWeb(answer.body);
    outgoing.on("close", () => body.destroy());
    return body.on("error", () => outgoing.end()).pipe(outgoing);
  }).listen(port, "127.0.0.1", () => console.log(`a pretend relay on http://127.0.0.1:${port}/`));
}
