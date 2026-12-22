// Records `snapshot.json` from a real Irori, in a scratch home made and thrown away here.
//
//     cargo build -p irori
//     node demo/record.mjs <path to irori>
//
// The home has the rooms and the floorplan in `seed/`, the Demo extension and all of its
// devices. It listens on this machine only, and its owner's password is made up for the run.

import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const here = import.meta.dirname;
const checkout = resolve(here, "..");
const program = process.argv[2];
if (!program) {
  console.error("usage: node demo/record.mjs <path to irori>");
  process.exit(2);
}

const port = process.env.DEMO_PORT ?? "8569";
const base = `http://127.0.0.1:${port}`;
const home = await mkdtemp(join(tmpdir(), "irori-demo-"));
await cp(join(here, "seed"), join(home, "config"), { recursive: true });

const server = spawn(
  resolve(program),
  ["run", "--bind", `127.0.0.1:${port}`, "--data", join(home, "data"), "--config", join(home, "config")],
  // Install builds the Demo extension from this checkout.
  { cwd: checkout, stdio: ["ignore", "ignore", "inherit"] },
);
let stopped = false;
const ended = new Promise((done) => server.once("exit", done));
server.once("exit", () => (stopped = true));

const headers = { "x-irori-ui": "1", "content-type": "application/json" };

async function ask(method, path, body) {
  const response = await fetch(base + path, { method, headers, body: body && JSON.stringify(body) });
  const cookie = response.headers.getSetCookie().map((cookie) => cookie.split(";")[0]);
  if (cookie.length) headers.cookie = cookie.join("; ");
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
  return text && JSON.parse(text);
}

async function until(what, ready) {
  for (let tries = 0; tries < 240; tries += 1) {
    if (stopped) throw new Error("irori stopped");
    const found = await ready().catch(() => null);
    if (found) return found;
    await new Promise((done) => setTimeout(done, 500));
  }
  throw new Error(`waited too long for ${what}`);
}

try {
  headers["x-irori-setup-code"] = await until("the setup code", async () =>
    (await readFile(join(home, "data/setup.code"), "utf8")).trim(),
  );
  await until("the server", () => ask("GET", "/api/health"));
  await ask("POST", "/api/setup", { name: "Demo", password: randomUUID() });
  delete headers["x-irori-setup-code"];
  await ask("POST", "/api/extensions/demo/install", {});
  await until("the demo devices", async () => (await ask("GET", "/api/home")).held?.length);
  await ask("POST", "/api/devices/add", { protocol: "demo" });
  // Not every entity has a value: a camera or a button has none to report.
  await until("the lights", async () => {
    const { states } = await ask("GET", "/api/home");
    const lights = states.filter((state) => state.entity_id.startsWith("light."));
    return lights.length && lights.every((state) => state.state);
  });

  // Lights that are on, so the plan has something to show.
  for (const id of ["light.living_room_lamp", "light.kitchen_ceiling_light"]) {
    await ask("POST", "/api/command", { entity_id: id, command: "turn_on" });
  }
  const snapshot = {
    recorded_at: new Date().toISOString(),
    session: await ask("GET", "/api/session"),
    // The boot id and the uptime belong to the run, not to the home.
    health: { ...(await ask("GET", "/api/health")), boot_id: "demo", uptime_ms: 0 },
    apps: await ask("GET", "/api/apps"),
    catalog: await ask("GET", "/api/catalog"),
    home: await ask("GET", "/api/home"),
  };
  await writeFile(join(here, "snapshot.json"), `${JSON.stringify(snapshot, null, 1)}\n`);
  console.log(`recorded ${snapshot.home.devices.length} devices, ${snapshot.home.entities.length} entities`);
} finally {
  server.kill();
  await ended;
  await rm(home, { recursive: true, force: true });
}
