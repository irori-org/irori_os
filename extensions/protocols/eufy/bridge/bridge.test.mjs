// Runs the real `bridge.mjs` as the extension does, with the stand-in library beside it.
//   node --test extensions/protocols/eufy/bridge/bridge.test.mjs

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { once } from "node:events";
import net from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const PORCH = "T8134FAKE000000A1";

/** The script, running, and the extension's end of the connection. */
async function bridge(t, email = "cam@example.com") {
  const dir = mkdtempSync(join(tmpdir(), "irori-eufy-"));
  const sdk = join(dir, "node_modules/@mega-yfue/eufy-sdk");
  cpSync(join(here, "fake-sdk"), sdk, { recursive: true });
  cpSync(join(here, "bridge.mjs"), join(dir, "bridge.mjs"));
  const server = net.createServer().listen(0, "127.0.0.1");
  await once(server, "listening");
  const child = spawn(process.execPath, [join(dir, "bridge.mjs")]);
  let log = "";
  child.stdout.on("data", (data) => (log += data));
  child.stderr.on("data", (data) => (log += data));
  const exited = once(child, "exit");
  t.after(async () => {
    child.kill("SIGKILL");
    await exited;
    server.close();
    rmSync(dir, { recursive: true });
  });
  child.stdin.write(`${JSON.stringify({ port: server.address().port, token: "secret" })}\n`);
  const [socket] = await once(server, "connection");

  const messages = [];
  const waiting = [];
  let buffer = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    while (buffer.length >= 4 && buffer.length >= 4 + buffer.readUInt32BE(0)) {
      const end = 4 + buffer.readUInt32BE(0);
      const payload = buffer.subarray(5, end);
      const kind = buffer[4];
      messages.push(
        kind === 0
          ? JSON.parse(payload)
          : kind === 1
            ? {
                type: "video",
                stream: payload.readUInt32BE(0),
                key: (payload[4] & 1) === 1,
                codec: payload[4] >> 1,
                size: [payload.readUInt16BE(5), payload.readUInt16BE(7)],
                data: payload.subarray(17),
              }
            : { type: "picture", id: payload.readUInt32BE(0), jpeg: payload.subarray(4) },
      );
      buffer = buffer.subarray(end);
    }
    for (const check of [...waiting]) check();
  });
  const self = {
    child,
    socket,
    exited,
    log: () => log,
    say(message) {
      const body = Buffer.from(JSON.stringify(message));
      const head = Buffer.alloc(5);
      head.writeUInt32BE(body.length + 1, 0);
      socket.write(Buffer.concat([head, body]));
    },
    /** The next message of this type, taken out of those that arrived. */
    hear(type, matches = () => true) {
      return new Promise((resolve, reject) => {
        const check = () => {
          const at = messages.findIndex((message) => message.type === type && matches(message));
          if (at < 0) return;
          clearTimeout(timer);
          waiting.splice(waiting.indexOf(check), 1);
          resolve(messages.splice(at, 1)[0]);
        };
        const timer = setTimeout(
          () => reject(new Error(`no ${type}; log: ${log}; have ${messages.map((m) => m.type)}`)),
          8000,
        );
        waiting.push(check);
        check();
      });
    },
    calls() {
      const file = join(sdk, "calls.log");
      if (!existsSync(file)) return [];
      return readFileSync(file, "utf8").trim().split("\n").map((line) => JSON.parse(line));
    },
    async order(...what) {
      const file = join(sdk, "control-port");
      while (!existsSync(file) || !readFileSync(file, "utf8")) {
        await new Promise((done) => setTimeout(done, 10));
      }
      const port = readFileSync(file, "utf8");
      await (await fetch(`http://127.0.0.1:${port}`, { method: "POST", body: JSON.stringify(what) })).text();
    },
  };
  assert.deepEqual(await self.hear("hello"), { type: "hello", token: "secret" });
  self.say({
    type: "start",
    email,
    password: "hunter2",
    country: "JP",
    identity: "0123456789abcdef",
    dir: join(dir, "data"),
  });
  assert.deepEqual(await self.hear("ready"), { type: "ready", signed_in: false });
  return self;
}

async function signedIn(t) {
  const script = await bridge(t);
  script.say({ type: "login" });
  assert.equal((await script.hear("login")).status, "ok");
  await script.hear("devices");
  return script;
}

const calls = (script, name) => script.calls().filter(([call]) => call === name);

test("nothing is asked of Eufy before the extension says so, and no camera is woken early", async (t) => {
  const script = await bridge(t);
  assert.deepEqual(script.calls(), [
    ["client", { openudid: "0123456789abcdef", country: "JP", prewarm: [], password: false }],
  ]);
});

test("a sign-in lists the cameras once and reports the event service", async (t) => {
  const script = await bridge(t);
  script.say({ type: "login" });
  assert.equal((await script.hear("login")).status, "ok");
  const { devices } = await script.hear("devices");
  assert.deepEqual(devices.map((device) => device.name), ["Porch", "Garden", "Side door"]);
  assert.equal(devices[0].properties.battery, 81);
  assert.equal(devices[0].properties.armingMode, 1);
  assert.deepEqual([devices[0].guest, devices[2].guest], [false, true]);
  assert.ok(devices[0].events.includes("personDetected"));
  assert.deepEqual(await script.hear("events"), { type: "events", connected: true });
  assert.equal(calls(script, "getDevices").length, 1);
});

test("a camera that cannot be read is named, not left out, and can be read alone later", async (t) => {
  const script = await bridge(t);
  await script.order("behave", { unreadable: PORCH });
  script.say({ type: "login" });
  const { devices, unread } = await script.hear("devices");
  assert.deepEqual(devices.map((device) => device.name), ["Garden", "Side door"]);
  assert.deepEqual(unread, [PORCH]);
  script.say({ type: "read", serials: [PORCH] });
  assert.deepEqual(await script.hear("unread"), { type: "unread", serials: [PORCH] });
  await script.order("behave", { unreadable: null });
  script.say({ type: "read", serials: [PORCH] });
  assert.equal((await script.hear("device")).device.name, "Porch");
  // The others were read once.
  assert.equal(calls(script, "getDevice").length, 5);
});

test("a sign-in that failed after Eufy answered is told apart from one that reached nobody", async (t) => {
  const offline = await bridge(t, "offline@example.com");
  offline.say({ type: "login" });
  const nobody = await offline.hear("login");
  assert.deepEqual([nobody.status, nobody.sent], ["unreachable", false]);

  const script = await bridge(t);
  await script.order("behave", { unwritable: true });
  script.say({ type: "login" });
  const failed = await script.hear("login");
  assert.deepEqual([failed.status, failed.sent], ["unreachable", true]);
});

test("only the client that signs in has the password, so the library never signs in by itself", async (t) => {
  const script = await signedIn(t);
  const clients = calls(script, "client").map(([, { password }]) => password);
  assert.deepEqual(clients, [false, true, false]);
  await script.order("behave", { rejected: true });
  script.say({ type: "list" });
  assert.deepEqual(await script.hear("signed_out"), { type: "signed_out" });
  assert.equal(calls(script, "sign in again").length, 0);
  // The extension signs in when it decides to.
  script.say({ type: "login" });
  assert.equal((await script.hear("login")).status, "ok");
  assert.equal((await script.hear("devices")).devices.length, 3);
  const real = calls(script, "login").filter(([, { restored }]) => !restored);
  assert.equal(real.length, 2);
});

test("a session that is rejected while a guard mode is set is reported", async (t) => {
  const script = await signedIn(t);
  await script.order("behave", { rejected: true });
  script.say({ type: "set_mode", id: 1, sn: PORCH, mode: 0 });
  assert.equal((await script.hear("reply")).error.code, "signed_out");
  await script.hear("signed_out");
});

test("a list that is not whole says so", async (t) => {
  const script = await bridge(t);
  await script.order("behave", { missing: PORCH });
  script.say({ type: "login" });
  const { devices, unread, partial } = await script.hear("devices");
  assert.deepEqual([devices.length, unread, partial], [2, [], true]);
  await script.order("behave", { missing: null });
  script.say({ type: "list" });
  assert.equal((await script.hear("devices")).partial, false);
});

test("a verification code, a wrong one first", async (t) => {
  const script = await bridge(t, "code@example.com");
  script.say({ type: "login" });
  assert.deepEqual(await script.hear("login"), { type: "login", status: "code", method: "email" });
  script.say({ type: "code", code: "000000" });
  assert.equal((await script.hear("login")).status, "refused");
  script.say({ type: "code", code: "123456" });
  assert.equal((await script.hear("login")).status, "ok");
});

test("a CAPTCHA, a refusal and no connection are told apart, without the account in them", async (t) => {
  for (const [who, status] of [["captcha", "captcha"], ["wrong", "refused"], ["offline", "unreachable"]]) {
    const script = await bridge(t, `${who}@example.com`);
    script.say({ type: "login" });
    const answer = await script.hear("login");
    assert.equal(answer.status, status);
    assert.doesNotMatch(JSON.stringify(answer), /example\.com/);
  }
});

test("events carry their age when Eufy gives a time, in seconds or milliseconds", async (t) => {
  const script = await signedIn(t);
  await script.order("personDetected", PORCH);
  const plain = await script.hear("event");
  assert.deepEqual([plain.sn, plain.name, plain.age_ms], [PORCH, "personDetected", undefined]);
  const tenMinutesAgo = Date.now() - 600_000;
  for (const time of [String(tenMinutesAgo), Math.floor(tenMinutesAgo / 1000)]) {
    await script.order("push", "motion", PORCH, time);
    const { age_ms: age } = await script.hear("event");
    assert.ok(age > 590_000 && age < 610_000, String(age));
  }
});

test("a guard mode is confirmed, refused, or not answered, and sent once each time", async (t) => {
  const script = await signedIn(t);
  script.say({ type: "set_mode", id: 1, sn: PORCH, mode: 0 });
  assert.deepEqual(await script.hear("reply"), { type: "reply", id: 1 });
  assert.equal((await script.hear("property")).value, 0);
  for (const [id, mode, code] of [[2, "refused", "refused"], [3, "silent", "silent"]]) {
    await script.order("behave", { mode });
    script.say({ type: "set_mode", id, sn: PORCH, mode: 63 });
    const { error } = await script.hear("reply");
    assert.equal(error.code, code);
    assert.doesNotMatch(error.detail, /T8134/);
  }
  assert.equal(calls(script, "setProperty").length, 3);
});

test("live video arrives with its size, changes size, and stops when told", async (t) => {
  const script = await signedIn(t);
  script.say({ type: "live", stream: 7, sn: PORCH, limit_ms: 60_000 });
  const first = await script.hear("video");
  assert.deepEqual([first.stream, first.key, first.codec, first.size], [7, true, 0, [640, 360]]);
  const smaller = await script.hear("video", (video) => video.size[0] === 320);
  assert.equal(smaller.key, true);
  const [[, , options]] = calls(script, "live");
  assert.deepEqual(options, { powered: "battery", batteryBudgetMs: 60_000, budgetGraceMs: 1000, lingerMs: 0 });
  script.say({ type: "stop", stream: 7 });
  while (!calls(script, "live_stop").length) await new Promise((done) => setTimeout(done, 20));
});

test("a stream that is stopped while it opens never starts", async (t) => {
  const script = await signedIn(t);
  script.say({ type: "live", stream: 1, sn: PORCH, limit_ms: 60_000 });
  while (!calls(script, "live").length) await new Promise((done) => setTimeout(done, 20));
  script.say({ type: "stop", stream: 1 });
  while (!calls(script, "live_abort").length) await new Promise((done) => setTimeout(done, 20));
  await new Promise((done) => setTimeout(done, 500));
  await assert.rejects(Promise.race([script.hear("video"), Promise.reject(new Error("none"))]));
});

test("the script stops a stream by itself at its limit", async (t) => {
  const script = await signedIn(t);
  script.say({ type: "live", stream: 1, sn: PORCH, limit_ms: 1000 });
  assert.equal((await script.hear("live_end")).error.code, "limit");
  // The camera is told at once, not after the library's usual 8 seconds.
  await new Promise((done) => setTimeout(done, 300));
  assert.equal(calls(script, "live_stop").length, 1);
});

test("a camera that is turned off says so", async (t) => {
  const script = await signedIn(t);
  await script.order("behave", { live: "CameraDisabledError" });
  script.say({ type: "live", stream: 1, sn: PORCH, limit_ms: 1000 });
  const { error } = await script.hear("live_end");
  assert.equal(error.code, "disabled");
  assert.doesNotMatch(error.detail, /T8134/);
});

test("when the extension dies, the stream stops and the script exits", async (t) => {
  for (const die of [(script) => script.socket.destroy(), (script) => script.child.stdin.end()]) {
    const script = await signedIn(t);
    script.say({ type: "live", stream: 1, sn: PORCH, limit_ms: 60_000 });
    await script.hear("video");
    die(script);
    const [code] = await script.exited;
    assert.equal(code, 0);
    assert.equal(calls(script, "live_stop").length, 1);
  }
});

test("the password and the email address are never logged", async (t) => {
  const script = await bridge(t, "wrong@example.com");
  script.say({ type: "login" });
  await script.hear("login");
  await script.order("emit", "error", { message: "bad: wrong@example.com hunter2 T8134FAKE000000A1" });
  await new Promise((done) => setTimeout(done, 100));
  assert.match(script.log(), /bad/);
  assert.doesNotMatch(script.log(), /example\.com|hunter2|T8134FAKE/);
});
