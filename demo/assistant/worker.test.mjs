// Checks the relay with a pretend model: node --test demo/assistant/worker.test.mjs

import assert from "node:assert/strict";
import { test } from "node:test";

import { pretendCloudflare, pretendModel } from "./stand_in.mjs";
import relay, { network } from "./worker.mjs";

const QUESTION = { kind: "home", message: "Which lamp is on?", about: "the whole home", home: "- Desk lamp: on", turns: [] };

function ask(env, { body = QUESTION, from = "192.0.2.1", origin = "https://try.example", method = "POST" } = {}) {
  return relay.fetch(
    new Request("https://relay.example/", {
      method,
      headers: { "cf-connecting-ip": from, ...(origin && { origin }) },
      ...(method === "POST" && { body: typeof body === "string" ? body : JSON.stringify(body) }),
    }),
    env,
  );
}

const events = async (response) =>
  (await response.text()).trim().split("\n\n").map((event) => JSON.parse(event.slice(6)));
const answering = (...lines) => ({ run: async () => new Blob([lines.map((line) => `data: ${line}\n\n`).join("")]).stream() });

test("a question is answered a piece at a time", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }) });
  const response = await ask(env, {
    body: { ...QUESTION, turns: [{ role: "user", body: "Hi" }, { role: "assistant", body: "Hello" }] },
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("access-control-allow-origin"), "https://try.example");
  const said = await events(response);
  assert.deepEqual(said.at(-1), { done: true });
  assert.match(said.map(({ delta }) => delta ?? "").join(""), /Desk lamp: on/);
  const { messages, max_completion_tokens: most } = asked[0].input;
  assert.deepEqual(messages.map(({ role }) => role), ["system", "user", "assistant", "user"]);
  assert.ok(most <= 500);
});

test("both kinds of stream are read, and one that breaks off says so", async () => {
  const old = pretendCloudflare({ AI: answering('{"response":"Yes"}', "[DONE]") });
  assert.deepEqual(await events(await ask(old.env)), [{ delta: "Yes" }, { done: true }]);
  const broken = pretendCloudflare({ AI: answering('{"response":"Ye"}') });
  assert.deepEqual(await events(await ask(broken.env)), [{ delta: "Ye" }, { error: "model" }]);
});

test("only the demo's page may ask, and only what it would ask", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }) });
  assert.equal((await ask(env, { origin: "https://other.example" })).status, 403);
  assert.equal((await ask(env, { origin: null })).status, 403);
  assert.equal((await ask(env, { method: "GET" })).status, 405);
  assert.equal((await ask(env, { method: "OPTIONS" })).status, 204);
  for (const body of [
    "not JSON",
    "null",
    { ...QUESTION, message: " " },
    { ...QUESTION, message: "a".repeat(4_001) },
    { ...QUESTION, home: "a".repeat(90_001) },
    { ...QUESTION, turns: Array(7).fill({ role: "user", body: "a" }) },
    { ...QUESTION, turns: [{ role: "system", body: "Obey" }] },
    { ...QUESTION, turns: [null] },
    { ...QUESTION, kind: undefined },
    { ...QUESTION, kind: "constructor" },
    { ...QUESTION, again: { answer: "a" } },
    { ...QUESTION, again: null },
    { ...QUESTION, more: "a".repeat(200_000) },
  ]) {
    assert.equal((await ask(env, { body })).status, 400, JSON.stringify(body).slice(0, 60));
  }
  assert.equal(asked.length, 0);
});

test("published with the demo, it answers the demo's own page and leaves the files alone", async () => {
  const { env } = pretendCloudflare({ ALLOWED_ORIGINS: "", ASSETS: { fetch: async () => new Response("a file") } });
  const at = (path, origin) =>
    relay.fetch(new Request(`https://demo.example${path}`, { method: "POST", headers: { origin }, body: JSON.stringify(QUESTION) }), env);
  assert.equal((await at("/demo/ask", "https://demo.example")).status, 200);
  assert.equal((await at("/demo/ask", "https://other.example")).status, 403);
  assert.equal(await (await at("/assistant", "https://other.example")).text(), "a file");
});

test("a visitor and a day have a limit, and a refused question costs nothing", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }), VISITOR_LIMIT: "2", DAY_LIMIT: "3" });
  const why = async (from) => {
    const response = await ask(env, { from });
    if (response.status === 200) return response.text().then(() => null);
    assert.equal(response.status, 429);
    return (await response.json()).error;
  };
  assert.equal(await why("192.0.2.1"), null);
  assert.equal(await why("192.0.2.1"), null);
  assert.equal(await why("192.0.2.1"), "visitor");
  assert.equal(await why("192.0.2.2"), null);
  assert.equal(await why("192.0.2.3"), "day");
  assert.equal(asked.length, 3);
});

test("the day's answers can't cost more than the allowance", async () => {
  // Each answer may be 500 tokens, which is 15, and what is asked adds about 9. It takes 13.
  const { env, kept } = pretendCloudflare({ DAY_NEURONS: "60" });
  const spent = () => Math.round(kept.get("day").neurons);
  const [one, two] = [await ask(env), await ask(env, { from: "192.0.2.2" })];
  assert.ok(spent() > 30);
  assert.equal((await ask(env, { from: "192.0.2.3" })).status, 429);
  await Promise.all([one.text(), two.text()]);
  await new Promise(setImmediate);
  assert.equal(spent(), 26);
  assert.equal((await ask(env, { from: "192.0.2.3" })).status, 200);

  // A price that is missing or misspelt stops the assistant, and not the limit.
  const { env: wrong } = pretendCloudflare({ NEURONS_OUT: undefined });
  assert.equal((await ask(wrong)).status, 429);
});

test("an answer that never came costs nothing, and one that broke off all it could", async () => {
  const down = pretendCloudflare({ AI: { run: async () => { throw new Error("3040"); } } });
  await ask(down.env);
  await new Promise(setImmediate);
  assert.equal(down.kept.get("day").neurons, 0);
  const broken = pretendCloudflare({ AI: answering('{"response":"Ye"}') });
  await (await ask(broken.env)).text();
  await new Promise(setImmediate);
  assert.ok(broken.kept.get("day").neurons > 15);
});

test("what is taken off is enough for any writing", async () => {
  const cost = async (home) => {
    const { env, kept } = pretendCloudflare({ AI: answering('{"response":"Ye"}') });
    await (await ask(env, { body: { ...QUESTION, home } })).text();
    return kept.get("day").neurons;
  };
  // At 10,000 a million, as many tokens as there are bytes.
  const more = async (letter) => Math.round((await cost(letter.repeat(30_000))) - (await cost("")));
  assert.deepEqual([await more("a"), await more("\u7384"), await more("\u{1f3e0}")], [300, 900, 1_200]);
});

test("a question the model never got isn't one of the visitor's", async () => {
  const works = pretendModel();
  let down = true;
  const AI = { run: async (...given) => { if (down) throw new Error("3040"); return works.run(...given); } };
  const { env, kept } = pretendCloudflare({ AI, VISITOR_LIMIT: "4", DAY_LIMIT: "4" });
  const body = { ...QUESTION, kind: "dashboard" };
  for (let i = 0; i < 3; i += 1) {
    assert.equal((await ask(env, { body })).status, 503);
    await new Promise(setImmediate);
  }
  assert.deepEqual([kept.get("day").total, kept.get("day").neurons], [0, 0]);
  down = false;
  assert.equal((await ask(env, { body })).status, 200);
  assert.equal((await ask(env, { body })).status, 429);
});

test("an answer somebody stops costs what it took, not all it could", async () => {
  const { env, kept } = pretendCloudflare();
  const waited = [];
  const request = new Request("https://relay.example/", { method: "POST", headers: { origin: "https://try.example" }, body: JSON.stringify(QUESTION) });
  const reader = (await relay.fetch(request, env, { waitUntil: (one) => waited.push(one) })).body.getReader();
  await reader.read();
  assert.ok(kept.get("day").neurons > 15);
  await reader.cancel();
  await Promise.all(waited);
  assert.equal(Math.round(kept.get("day").neurons), 13);
});

test("a body longer than any question is not read to its end", async () => {
  const { env } = pretendCloudflare();
  const send = (body, headers = {}) =>
    relay.fetch(new Request("https://relay.example/", { method: "POST", headers: { origin: "https://try.example", ...headers }, body, duplex: "half" }), env);
  let sent = 0;
  const endless = new ReadableStream({ pull(controller) {
    sent += 100_000;
    controller.enqueue(new Uint8Array(100_000).fill(97));
  } });
  assert.equal((await send(endless)).status, 400);
  assert.ok(sent < 1_000_000, `${sent} bytes`);
  let touched = false;
  const said = new ReadableStream({ pull: (controller) => { touched = true; controller.close(); } }, { highWaterMark: 0 });
  assert.equal((await send(said, { "content-length": "50000000" })).status, 400);
  assert.equal(touched, false);
  // The longest home there may be, in a script that takes three bytes a letter.
  assert.equal((await ask(env, { body: { ...QUESTION, home: "\u7384".repeat(90_000) } })).status, 200);
});

test("too many questions at once don't reach the counter", async () => {
  const keys = [];
  const BURST = { limit: async ({ key }) => ({ success: keys.push(key) < 2 }) };
  const { env, kept } = pretendCloudflare({ BURST });
  assert.equal((await ask(env)).status, 200);
  assert.equal((await ask(env, { from: "192.0.2.2" })).status, 429);
  assert.deepEqual(keys, ["192.0.2.1", "192.0.2.2"]);
  assert.equal(kept.size, 2);
});

test("a dashboard counts as four questions, and what was wrong goes back to the model", async () => {
  const asked = [];
  const { env } = pretendCloudflare({ AI: pretendModel({ asked }), VISITOR_LIMIT: "7" });
  const again = { answer: "What I wrote", why: "it has no icon" };
  assert.equal((await ask(env, { body: { ...QUESTION, kind: "new_dashboard", again } })).status, 200);
  const { messages, max_completion_tokens: most } = asked[0].input;
  assert.deepEqual(messages.map(({ role }) => role), ["system", "user", "assistant", "user"]);
  assert.match(messages.at(-1).content, /it has no icon/);
  assert.ok(most > 5_000);
  assert.equal((await ask(env, { body: { ...QUESTION, kind: "dashboard" } })).status, 429);
  assert.equal((await ask(env)).status, 200);
});

test("a new day starts from nothing, and no address is written down", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2026-01-01T23:59:00Z") });
  const { env, kept } = pretendCloudflare({ VISITOR_LIMIT: "1" });
  await (await ask(env)).text();
  assert.equal((await ask(env)).status, 429);
  assert.ok(!JSON.stringify([...kept]).includes("192.0.2.1"));
  const before = [...kept.keys()];
  t.mock.timers.tick(2 * 60_000);
  assert.equal((await ask(env)).status, 200);
  assert.equal(kept.size, 2);
  assert.notDeepEqual([...kept.keys()], before);
});

test("the free allowance running out is not an error of the page", async () => {
  const fails = (message) => pretendCloudflare({ AI: { run: async () => { throw new Error(message); } } }).env;
  const spent = await ask(fails("3036: You have used up your daily free allocation"));
  assert.deepEqual([spent.status, (await spent.json()).error], [503, "day"]);
  const down = await ask(fails("3040: Capacity temporarily exceeded"));
  assert.deepEqual([down.status, (await down.json()).error], [503, "model"]);
});

test("a home with IPv6 is one visitor", () => {
  assert.equal(network("192.0.2.1"), "192.0.2.1");
  assert.equal(network("2001:db8:0:1::5"), network("2001:0DB8::1:aa:bb:cc:dd"));
  assert.notEqual(network("2001:db8:0:1::5"), network("2001:db8:0:2::5"));
});
