// A stand-in for `@mega-yfue/eufy-sdk` 0.7.0: the part of its interface that `bridge.mjs` uses,
// written from the library's published types. It contacts no server and no camera.
//
// Copy this directory to `node_modules/@mega-yfue/eufy-sdk` beside `bridge.mjs`. It writes what
// it was asked to `calls.log`, one JSON value a line, and listens for orders on the port in
// `control-port`: POST a JSON array to make the client emit an event, such as
// `["motion", "T8134FAKE000000A1"]`.
//
// The email address chooses what happens at the sign-in: `code@…` needs the code 123456,
// `captcha@…` gets a CAPTCHA, `wrong@…` is refused, `offline@…` reaches nobody, and any other is
// signed in.

import { EventEmitter } from "node:events";
import { appendFileSync, existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

function record(...call) {
  appendFileSync(join(here, "calls.log"), `${JSON.stringify(call)}\n`);
}

function named(name, message, extra = {}) {
  return Object.assign(new Error(message), { name, ...extra });
}

export const LoginStatus = { Ok: "ok", Captcha: "captcha", TwoFactor: "2fa" };

export class FileSessionStore {
  constructor(path) {
    this.path = path;
  }
  load() {
    return existsSync(this.path) ? JSON.parse(readFileSync(this.path, "utf8")) : null;
  }
  save(value) {
    writeFileSync(this.path, JSON.stringify(value), { mode: 0o600 });
  }
  clear() {
    rmSync(this.path, { force: true });
  }
}
export class FileFcmStore extends FileSessionStore {}

const PORCH = "T8134FAKE000000A1";
const GARDEN = "T8134FAKE000000A2";
const WALL = "T81A0FAKE000000A3";

function camera(sn, name, model, properties, more = {}) {
  return {
    record: {
      sn,
      name,
      model,
      category: "eufy_security",
      stationSn: sn,
      channel: 0,
      memberType: 1,
      ...more,
    },
    properties: { armingMode: 1, charging: true, wifiRssi: -58, ...properties },
  };
}

const HOUSE = [
  camera(PORCH, "Porch", "T8134", { battery: 81, batteryTemperature: 12 }),
  camera(GARDEN, "Garden", "T8134", { battery: 64, batteryTemperature: 11 }),
  camera(WALL, "Side door", "T81A0", { battery: 97 }, { memberType: 0 }),
];

/** Whole access units of an Annex B file: each starts at a unit delimiter. */
function accessUnits(file, codec) {
  const data = readFileSync(join(here, file));
  const delimiter = codec === "h264" ? (byte) => (byte & 0x1f) === 9 : (byte) => ((byte >> 1) & 0x3f) === 35;
  const starts = [];
  for (let at = 0; at + 4 < data.length; at++) {
    if (data[at] === 0 && data[at + 1] === 0 && data[at + 2] === 1 && delimiter(data[at + 3])) {
      starts.push(at);
    }
  }
  return starts.map((start, index) => data.subarray(start, starts[index + 1]));
}

const CLIPS = {
  big: { file: "big.h264", codec: "h264", width: 640, height: 360 },
  small: { file: "small.h264", codec: "h264", width: 320, height: 180 },
  hevc: { file: "small.h265", codec: "h265", width: 320, height: 180 },
};
/** Every clip has a keyframe each 15 frames. */
const GROUP = 15;

/** Whether an access unit is one: a browser refuses an ordinary frame that is called a keyframe. */
function isKeyframe(unit, codec) {
  for (let at = 0; at + 3 < unit.length; at++) {
    if (unit[at] !== 0 || unit[at + 1] !== 0 || unit[at + 2] !== 1) continue;
    const kind = codec === "h264" ? unit[at + 3] & 0x1f : (unit[at + 3] >> 1) & 0x3f;
    if (codec === "h264" ? kind === 5 : kind === 19 || kind === 20) return true;
  }
  return false;
}

let behaviour = { open_ms: 300, clips: ["big", "small"], mode: "ok" };

/** The newest client: orders are for it. */
let current;
const orders = createServer((request, response) => {
  let body = "";
  request.on("data", (chunk) => (body += chunk));
  request.on("end", () => {
    current.order(JSON.parse(body));
    response.end("ok");
  });
});
orders.listen(0, "127.0.0.1", () =>
  writeFileSync(join(here, "control-port"), String(orders.address().port)),
);
orders.unref();

class FakeStream extends EventEmitter {
  constructor(sn, options) {
    super();
    this.sn = sn;
    this.options = options;
    this.at = 0;
    this.clip = undefined;
    this.timer = setInterval(() => this.frame(), 66);
  }
  frame() {
    // Three groups of one clip, then the next: a camera changes its resolution while it streams.
    const which = CLIPS[behaviour.clips[Math.floor(this.at / (GROUP * 3)) % behaviour.clips.length]];
    which.units ??= accessUnits(which.file, which.codec);
    if (this.clip !== which) {
      this.clip = which;
      this.emit("video-config", { codec: which.codec, width: which.width, height: which.height });
    }
    const index = this.at % which.units.length;
    this.at += 1;
    this.emit("video", {
      data: which.units[index],
      codec: which.codec,
      keyframe: isKeyframe(which.units[index], which.codec),
      width: which.width,
      height: which.height,
    });
  }
  stop() {
    if (!this.timer) return;
    clearInterval(this.timer);
    this.timer = undefined;
    // The library keeps the camera streaming for a while, unless it is told not to.
    setTimeout(() => record("live_stop", this.sn), this.options.lingerMs ?? 8000);
    this.emit("stop");
  }
}

class FakeDevice {
  constructor(entry) {
    this.entry = entry;
  }
  getProperty(name) {
    return this.entry.properties[name];
  }
  describe() {
    return {
      name: this.entry.record.name,
      capabilities: ["camera", "battery", "arming", "motion", "person_detection"],
      details: [
        { capability: "motion", events: ["motion"] },
        { capability: "person_detection", events: ["personDetected", "strangerDetected"] },
        { capability: "arming", events: ["armingModeChanged", "alarm"] },
      ],
    };
  }
  camera() {
    const { sn } = this.entry.record;
    return {
      async snapshotStored() {
        const picture = join(here, "picture.jpg");
        if (!existsSync(picture)) throw named("StoredSnapshotUnavailableError", "none");
        return readFileSync(picture);
      },
      async live(options) {
        const { signal, ...rest } = options;
        record("live", sn, rest);
        await new Promise((resolve, reject) => {
          const timer = setTimeout(resolve, behaviour.open_ms);
          signal.addEventListener("abort", () => {
            clearTimeout(timer);
            record("live_abort", sn);
            reject(named("AbortError", "aborted"));
          });
        });
        if (behaviour.live) throw named(behaviour.live, `camera ${sn} says no`);
        return new FakeStream(sn, rest);
      },
    };
  }
}

export class EufyMega extends EventEmitter {
  constructor(options) {
    super();
    this.options = options;
    this.session = options.store.load();
    this.devices = new Map();
    this.registry = { lastRefreshPartial: false };
    record("client", {
      openudid: options.openudid,
      country: options.countryCode,
      prewarm: options.prewarmEvents,
      password: Boolean(options.password),
    });
    current = this;
  }

  get loggedIn() {
    return Boolean(this.session);
  }

  order([what, ...rest]) {
    if (what === "behave") {
      behaviour = { ...behaviour, ...rest[0] };
    } else if (what === "push") {
      // A push message, and the event it carries.
      const [name, deviceSn, event_time] = rest;
      this.emit("push", { deviceSn, payload: { event_time } });
      this.emit("event", { deviceSn, eventName: name });
    } else if (what === "property") {
      const [deviceSn, property, value] = rest;
      HOUSE.find(({ record: { sn } }) => sn === deviceSn).properties[property] = value;
      this.emit("propertyChanged", { deviceSn, property, value });
    } else if (what === "expire") {
      this.session = null;
      this.options.store.clear();
      this.emit("sessionExpired", named("SessionExpiredError", "expired", rest[0]));
    } else if (what === "emit") {
      this.emit(...rest);
    } else {
      this.emit("event", { deviceSn: rest[0], eventName: what });
    }
  }

  signedIn() {
    if (behaviour.unwritable) throw named("Error", "EROFS: read-only file system");
    this.session = { token: "made up" };
    this.options.store.save(this.session);
    return { status: LoginStatus.Ok, session: this.session };
  }

  async login() {
    record("login", { restored: this.loggedIn });
    if (!this.loggedIn && !this.options.password) throw new Error("no password");
    if (this.loggedIn) return { status: LoginStatus.Ok, session: this.session };
    const [who] = this.options.email.split("@");
    if (who === "offline") throw new TypeError("fetch failed");
    // Any other gets an answer.
    await fetch("data:,made-up");
    if (who === "code") return { status: LoginStatus.TwoFactor, method: "email" };
    if (who === "captcha") return { status: LoginStatus.Captcha, image: "data:", retry: false };
    if (who === "wrong") {
      throw named("MegaApiError", `wrong password for ${this.options.email}`, { code: 26006, status: 200 });
    }
    return this.signedIn();
  }

  async submitVerifyCode(code) {
    record("code", code);
    if (code !== "123456") throw named("MegaApiError", "wrong code", { code: 26050, status: 200 });
    return this.signedIn();
  }

  async waitForRealtime() {
    const push = { required: 1, ready: 1, failed: 0, pending: 0 };
    this.emit("pushConnect");
    return { state: "ready", push };
  }

  /**
   * Eufy rejects the session, as `behaviour.rejected` orders. With a password the library signs in
   * again by itself, and the caller sees nothing. Without one, only the caller gets the error.
   */
  checkSession() {
    if (!behaviour.rejected) return;
    behaviour.rejected = false;
    if (this.options.password) {
      record("sign in again");
      return;
    }
    this.session = null;
    this.options.store.clear();
    throw named("SessionExpiredError", "the session was rejected");
  }

  async getDevices() {
    record("getDevices");
    this.checkSession();
    // As the library does: a part that fails is left out, without an error.
    this.registry.lastRefreshPartial = Boolean(behaviour.missing);
    return HOUSE.map((entry) => entry.record).filter(({ sn }) => sn !== behaviour.missing);
  }

  async getDevice(sn) {
    record("getDevice", sn);
    if (behaviour.unreadable === sn) throw named("TimeoutError", `${sn} did not answer`);
    return new FakeDevice(HOUSE.find((entry) => entry.record.sn === sn));
  }

  async setProperty(sn, name, value) {
    record("setProperty", sn, name, value);
    this.checkSession();
    if (behaviour.mode === "refused") {
      throw named("CommandResultError", `${sn} refused command 1224 with code -104`, { code: -104 });
    }
    if (behaviour.mode === "silent") {
      throw named("CommandResultError", `${sn} did not answer command 1224`, { code: undefined });
    }
    HOUSE.find((entry) => entry.record.sn === sn).properties[name] = value;
    this.emit("event", { deviceSn: sn, eventName: "armingModeChanged" });
  }

  async disconnect() {
    record("disconnect");
  }
}
