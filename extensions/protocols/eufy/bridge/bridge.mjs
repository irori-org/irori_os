// The Node.js half of the Eufy extension.
//
// It loads `@mega-yfue/eufy-sdk` and gives the extension (Rust) only what it uses: sign-in, the
// list of cameras, their events and readings, the guard mode, the stored picture and live video.
// The extension decides everything else, such as when to sign in and how long video may run.
//
// The two halves talk over one TCP connection on 127.0.0.1. The extension listens; this script
// reads the port and a one-time token from its standard input and connects. The account's email
// and password arrive over that connection, so they are never in a command line, an environment
// variable or the log. When the connection or the standard input closes, every stream stops and
// this process exits: no camera keeps sending because its viewer's process died.
//
// A frame is `u32 length` (of what follows), `u8 type`, payload; numbers are big-endian.
//   type 0: JSON, both directions.
//   type 1: video, to the extension: `u32 stream, u8 flags, u16 width, u16 height, f64 ms`,
//           then one whole access unit in Annex B. Flags: bit 0 keyframe, bits 1-2 the codec
//           (0 H.264, 1 H.265, 2 anything else).
//   type 2: a JPEG picture, to the extension: `u32 request id`, then the picture.

import { mkdirSync } from "node:fs";
import net from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";

const JSON_FRAME = 0;
const VIDEO_FRAME = 1;
const PICTURE_FRAME = 2;

/** The largest frame accepted from the extension: requests are small. */
const LARGEST_REQUEST = 1024 * 1024;
/** Unsent bytes after which video is dropped until the next keyframe. */
const MOST_WAITING = 8 * 1024 * 1024;
/** How long the event service has to connect before its state is reported. */
const EVENTS_CONNECT_MS = 60_000;
/** How long disconnecting may take before the process exits anyway. */
const DISCONNECT_MS = 2_000;
/** How long the library has to tell the cameras to stop, before it is disconnected. */
const STOPPING_MS = 100;

/** The readings the extension uses. Others are not sent. */
const PROPERTIES = new Set([
  "battery",
  "charging",
  "batteryTemperature",
  "wifiRssi",
  "armingMode",
]);

let socket;
let sdk;
/** The client that everything but a sign-in uses. It has no password: see `makeClient`. */
let eufy;
/** The client of the sign-in in progress. */
let signer;
/** What `start` gave. */
let account;
let secrets = [];
let closing = false;
/**
 * How many requests any server has answered. The library agrees on a key with Eufy before it sends
 * a password, so a sign-in during which nothing answered did not reach Eufy.
 */
let answers = 0;
const plainFetch = globalThis.fetch;
globalThis.fetch = async (...request) => {
  const response = await plainFetch(...request);
  answers += 1;
  return response;
};
/** Device objects by serial. The SDK holds them weakly, so they are held here. */
const devices = new Map();
/** The account's records by serial, as last listed. */
const records = new Map();
/** Live streams by the extension's stream id. */
const streams = new Map();
/** The push message being delivered, to know when its event happened. */
let lastPush;

/** Removes serial numbers and account details from a text for the log or the page. */
function clean(text) {
  let out = String(text);
  for (const secret of secrets) out = out.split(secret).join("…");
  return out.replace(/\bT[0-9A-Z]{3,5}[0-9A-Z]{8,}\b/g, "…").slice(0, 300);
}

function log(...parts) {
  console.log(parts.map(clean).join(" "));
}

function frame(type, ...parts) {
  if (!socket || socket.destroyed) return;
  const length = parts.reduce((sum, part) => sum + part.length, 1);
  const head = Buffer.alloc(5);
  head.writeUInt32BE(length, 0);
  head.writeUInt8(type, 4);
  socket.cork();
  socket.write(head);
  for (const part of parts) socket.write(part);
  socket.uncork();
}

function send(message) {
  frame(JSON_FRAME, Buffer.from(JSON.stringify(message)));
}

/** What went wrong, as a code the extension has a sentence for. */
function failure(error) {
  const detail = clean(error?.message ?? error);
  const code = (() => {
    switch (error?.name) {
      case "CommandResultError":
        return error.code === undefined ? "silent" : "refused";
      case "CapabilityNotSupportedError":
        return "unsupported";
      case "StationUnreachableError":
        return "unreachable";
      case "CameraDisabledError":
        return "disabled";
      case "StoredSnapshotUnavailableError":
        return "no_picture";
      case "SessionExpiredError":
        return "signed_out";
      default:
        return "failed";
    }
  })();
  return { code, detail };
}

// --- Signing in ---------------------------------------------------------------------------

function start(message) {
  secrets = [message.email, message.password].filter((secret) => secret.length > 3);
  mkdirSync(message.dir, { recursive: true, mode: 0o700 });
  account = message;
  eufy = makeClient("");
  listen(eufy);
  send({ type: "ready", signed_in: Boolean(eufy.loggedIn) });
}

/**
 * A client of the library, which takes up the stored session if there is one.
 *
 * One that has the password signs in again by itself when Eufy rejects its session. The extension
 * would not know, and could not limit it. So the password is only for the client that signs in,
 * which is then replaced by one without it: that one reports a rejected session, and stops.
 */
function makeClient(password, more = {}) {
  const client = new sdk.EufyMega({
    email: account.email,
    password,
    countryCode: account.country,
    // One identity for this installation. The SDK's own default comes from the email address, so
    // two programs that use the SDK with one account would sign each other out.
    openudid: account.identity,
    store: sessionStore(),
    pushStore: new sdk.FileFcmStore(join(account.dir, "push.json")),
    // Nothing wakes a battery camera ahead of time.
    prewarmEvents: [],
    logger: {
      // The SDK writes raw answers at this level.
      debug() {},
      info() {},
      warn: (text) => log("warning:", text),
      error: (text) => log("warning:", text),
    },
    ...more,
  });
  // One that nobody listens for would end the process.
  client.on("error", (error) => log("warning:", error?.message ?? error));
  return client;
}

function sessionStore() {
  return new sdk.FileSessionStore(join(account.dir, "session.json"));
}

/** Closes a client's connections. Nothing it still says is heard. */
async function dispose(client) {
  if (!client) return;
  client.removeAllListeners();
  client.on("error", () => {});
  let timer;
  const late = new Promise((resolve) => {
    timer = setTimeout(resolve, DISCONNECT_MS);
  });
  await Promise.race([client.disconnect().catch(() => {}), late]);
  clearTimeout(timer);
}

/** Signs in anew, with the password. */
async function login() {
  const before = [eufy, signer];
  eufy = undefined;
  // It opens no connection for events: the client that replaces it does.
  sessionStore().clear();
  const mine = makeClient(account.password, { autoRealtime: false });
  signer = mine;
  for (const stream of [...streams.keys()]) endLive(stream, { code: "signed_out", detail: "" });
  devices.clear();
  await Promise.all(before.map(dispose));
  await signIn(mine, () => mine.login());
}

async function enterCode(code) {
  const mine = signer;
  await signIn(mine, () => {
    if (!mine) throw new Error("no sign-in waits for a code");
    return mine.submitVerifyCode(code);
  });
}

/** Takes up the stored session. Eufy is not asked, so this is not a sign-in. */
async function resume() {
  if (!eufy?.loggedIn) throw new Error("the session was not stored");
  return eufy.login();
}

/** Runs one step of a sign-in by `client`, if any, and says how it ended. */
async function signIn(client, step) {
  const before = answers;
  try {
    let result = await step();
    // Another sign-in has started since.
    if (client !== signer) return;
    if (client && result.status === sdk.LoginStatus.Ok) {
      signer = undefined;
      await dispose(client);
      eufy = makeClient("");
      listen(eufy);
      result = await resume();
    }
    if (result.status === sdk.LoginStatus.Ok) {
      send({ type: "login", status: "ok" });
      void afterSignIn();
    } else if (result.status === sdk.LoginStatus.TwoFactor) {
      send({ type: "login", status: "code", method: String(result.method ?? "") });
    } else {
      send({ type: "login", status: "captcha" });
    }
  } catch (error) {
    if (client && signer && client !== signer) return;
    // The server answered and said no, or nothing answered.
    const answered = error?.name === "MegaApiError" && !(error.status >= 500);
    send({
      type: "login",
      status: answered ? "refused" : "unreachable",
      // Whether this may count as a sign-in at Eufy.
      sent: answers > before,
      detail: clean(error?.message ?? error),
    });
  }
}

async function afterSignIn() {
  const client = eufy;
  await list();
  if (client !== eufy) return;
  try {
    const ready = await client.waitForRealtime({ timeoutMs: EVENTS_CONNECT_MS });
    if (ready.push.required > 0 && ready.push.ready === 0) {
      send({ type: "events", connected: false });
    }
  } catch (error) {
    log("warning: event service:", error?.message);
  }
}

/** Tells the extension when an error means that Eufy rejected the session. */
function rejected(error) {
  if (error?.name !== "SessionExpiredError") return false;
  send({ type: "signed_out" });
  return true;
}

function listen(eufy) {
  eufy.on("push", (event) => {
    const raw = event.payload?.event_time ?? event.raw?.payload?.event_time;
    const at = Number(raw);
    // Seconds or milliseconds, depending on the camera.
    lastPush = at > 0 ? { sn: event.deviceSn, at: at < 1e11 ? at * 1000 : at } : undefined;
    // The SDK emits the push's events before this callback's turn of the event loop ends.
    queueMicrotask(() => {
      lastPush = undefined;
    });
  });
  eufy.on("event", (event) => {
    const sn = event.deviceSn;
    if (!sn || event.eventName === "propertyChanged") return;
    if (event.eventName === "armingModeChanged") {
      const value = devices.get(sn)?.getProperty("armingMode");
      if (value !== undefined) send({ type: "property", sn, name: "armingMode", value });
      return;
    }
    const at = lastPush && lastPush.sn === sn ? lastPush.at : undefined;
    send({ type: "event", sn, name: event.eventName, age_ms: at && Math.max(0, Date.now() - at) });
  });
  eufy.on("propertyChanged", ({ deviceSn, property, value }) => {
    if (!PROPERTIES.has(property)) return;
    const now = value ?? devices.get(deviceSn)?.getProperty(property);
    if (now !== undefined) send({ type: "property", sn: deviceSn, name: property, value: now });
  });
  eufy.on("availability", ({ entity, availability }) => {
    send({ type: "availability", sn: entity.sn, available: availability === "available" });
  });
  eufy.on("deviceAdded", (record) => void add(record));
  eufy.on("deviceRemoved", (record) => {
    devices.delete(record.sn);
    records.delete(record.sn);
    send({ type: "removed", sn: record.sn });
  });
  eufy.on("pushConnect", () => send({ type: "events", connected: true }));
  eufy.on("pushDisconnect", () => send({ type: "events", connected: false }));
  eufy.on("sessionExpired", () => send({ type: "signed_out" }));
}

// --- Cameras ------------------------------------------------------------------------------

/** Lists the account's devices once. This wakes the cameras that have no HomeBase. */
async function list() {
  try {
    const found = [];
    // In the account, but not readable now. The extension must not take these for removed.
    const unread = [];
    const listed = await eufy.getDevices();
    const partial = eufy.registry?.lastRefreshPartial !== false;
    records.clear();
    for (const record of listed) records.set(record.sn, record);
    for (const record of listed) {
      const device = await describe(record);
      if (device) found.push(device);
      // Irori shows only cameras, so another kind of device is not worth another try.
      else if (record.category === "eufy_security") unread.push(record.sn);
    }
    // When a part of Eufy's cloud fails, the library answers with the rest and gives no error: a
    // camera that is missing then may still be in the account. It keeps that fact in a private
    // field. The version is fixed (`install.rs`), and without the field no list counts as whole.
    send({ type: "devices", devices: found, unread, partial });
  } catch (error) {
    // The library announces a rejected session only for its own requests, not for this one.
    if (!rejected(error)) send({ type: "devices_failed", detail: clean(error?.message ?? error) });
  }
}

/** Reads some devices again, without the others: reading one can wake it. */
async function read(serials) {
  const unread = [];
  try {
    for (const sn of serials) {
      const record = records.get(sn);
      if (!record) continue;
      const device = await describe(record);
      if (device) send({ type: "device", device });
      else unread.push(sn);
    }
  } catch (error) {
    rejected(error);
    return;
  }
  if (unread.length > 0) send({ type: "unread", serials: unread });
}

async function add(record) {
  records.set(record.sn, record);
  await read([record.sn]);
}

/** `undefined` when it does not answer. A rejected session is thrown: it concerns all of them. */
async function describe(record) {
  try {
    const device = await eufy.getDevice(record.sn);
    devices.set(record.sn, device);
    const manifest = device.describe();
    const properties = {};
    for (const name of PROPERTIES) {
      const value = device.getProperty(name);
      if (value !== undefined) properties[name] = value;
    }
    return {
      sn: record.sn,
      name: record.name ?? manifest.name,
      model: record.model,
      category: record.category,
      station: record.stationSn,
      guest: record.memberType === 0,
      capabilities: [...manifest.capabilities],
      events: manifest.details.flatMap((detail) => [...detail.events]),
      properties,
    };
  } catch (error) {
    if (error?.name === "SessionExpiredError") throw error;
    log("warning: could not read a device:", error?.message);
    return undefined;
  }
}

async function setMode({ id, sn, mode }) {
  try {
    // Resolves when the device confirms it. The SDK sends it once.
    await eufy.setProperty(sn, "armingMode", mode);
    send({ type: "reply", id });
  } catch (error) {
    send({ type: "reply", id, error: failure(error) });
    rejected(error);
  }
}

/** The picture of the last event, as Eufy's push message carried it. Never wakes the camera. */
async function picture({ id, sn }) {
  try {
    const stored = devices.get(sn)?.camera?.()?.snapshotStored;
    if (!stored) throw Object.assign(new Error("no picture"), { name: "StoredSnapshotUnavailableError" });
    const jpeg = await stored();
    const head = Buffer.alloc(4);
    head.writeUInt32BE(id, 0);
    frame(PICTURE_FRAME, head, jpeg);
  } catch (error) {
    send({ type: "reply", id, error: failure(error) });
    rejected(error);
  }
}

// --- Live video ---------------------------------------------------------------------------

async function live({ stream, sn, limit_ms: limit }) {
  const entry = { abort: new AbortController(), handle: undefined, timer: undefined };
  streams.set(stream, entry);
  // The extension stops the stream first. This is for when it can't.
  entry.timer = setTimeout(() => endLive(stream, { code: "limit", detail: "" }), limit);
  try {
    const camera = devices.get(sn)?.camera?.();
    if (!camera?.live) throw new Error("the camera has no live video");
    const handle = await camera.live({
      // Always the battery rules, whatever power source the camera reports: the SDK then stops
      // the stream by itself too, unless its time is extended, and nothing here extends it.
      powered: "battery",
      batteryBudgetMs: limit,
      budgetGraceMs: 1_000,
      // By default the library keeps the camera streaming for 8 seconds after the stop, and gives
      // that old stream, with what is left of its time, to whoever watches again.
      lingerMs: 0,
      signal: entry.abort.signal,
    });
    // Before anything can stop it: an "error" event that nobody listens for ends the process.
    handle.on("error", (error) => endLive(stream, failure(error)));
    if (streams.get(stream) !== entry) {
      // Stopped while it was opening.
      handle.stop();
      return;
    }
    entry.handle = handle;
    let config = { width: 0, height: 0 };
    let skipping = true;
    handle.on("video-config", (next) => {
      config = next;
    });
    handle.on("video", (video) => {
      if (streams.get(stream) !== entry) return;
      if (socket.writableLength > MOST_WAITING) skipping = true;
      else if (video.keyframe) skipping = false;
      if (skipping) return;
      const codec = { h264: 0, h265: 1 }[video.codec ?? config.codec] ?? 2;
      const head = Buffer.alloc(17);
      head.writeUInt32BE(stream, 0);
      head.writeUInt8((video.keyframe ? 1 : 0) | (codec << 1), 4);
      head.writeUInt16BE(config.width || video.width, 5);
      head.writeUInt16BE(config.height || video.height, 7);
      head.writeDoubleBE(performance.now(), 9);
      frame(VIDEO_FRAME, head, video.data);
    });
    handle.on("stop", () => endLive(stream, { code: "ended", detail: "" }));
  } catch (error) {
    endLive(stream, failure(error));
    rejected(error);
  }
}

/** Stops a stream, and says why unless the extension asked for it. */
function endLive(stream, error) {
  const entry = streams.get(stream);
  if (!entry) return;
  streams.delete(stream);
  clearTimeout(entry.timer);
  entry.abort.abort();
  try {
    entry.handle?.stop();
  } catch (problem) {
    log("warning: could not stop a stream:", problem?.message);
  }
  if (error) send({ type: "live_end", stream, error });
}

// --- The connection -----------------------------------------------------------------------

function handle(message) {
  switch (message.type) {
    case "start":
      return start(message);
    case "login":
      return void login();
    case "resume":
      return void signIn(undefined, resume);
    case "code":
      return void enterCode(message.code);
    case "list":
      return void list();
    case "read":
      return void read(message.serials);
    case "set_mode":
      return void setMode(message);
    case "picture":
      return void picture(message);
    case "live":
      return void live(message);
    case "stop":
      return endLive(message.stream);
    default:
      log("warning: unknown request", message.type);
  }
}

async function shutdown() {
  if (closing) return;
  closing = true;
  setTimeout(() => process.exit(0), DISCONNECT_MS);
  const live = [...streams.keys()];
  for (const stream of live) endLive(stream);
  // The library tells the cameras to stop a moment later.
  if (live.length > 0) await new Promise((resolve) => setTimeout(resolve, STOPPING_MS));
  await Promise.all([eufy, signer].map(dispose));
  process.exit(0);
}

function connect({ port, token }) {
  socket = net.connect({ host: "127.0.0.1", port });
  socket.setNoDelay(true);
  socket.on("connect", () => send({ type: "hello", token }));
  socket.on("error", (error) => log("warning: connection to the extension:", error.message));
  socket.on("close", () => void shutdown());
  let waiting = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    waiting = Buffer.concat([waiting, chunk]);
    while (waiting.length >= 4) {
      const length = waiting.readUInt32BE(0);
      if (length < 1 || length > LARGEST_REQUEST) return void socket.destroy();
      if (waiting.length < 4 + length) return;
      const type = waiting.readUInt8(4);
      const payload = waiting.subarray(5, 4 + length);
      waiting = waiting.subarray(4 + length);
      if (type === JSON_FRAME) handle(JSON.parse(payload.toString("utf8")));
    }
  });
}

process.on("SIGTERM", () => void shutdown());
process.on("SIGINT", () => void shutdown());
process.on("unhandledRejection", (error) => log("warning:", error?.message ?? error));

sdk = await import("@mega-yfue/eufy-sdk");
const input = createInterface({ input: process.stdin });
input.once("line", (line) => connect(JSON.parse(line)));
input.once("close", () => void shutdown());
