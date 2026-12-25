// Stands in for an extension while `record.mjs` records: tells Irori about the devices in a file
// of `devices/`, in the extension's own words, and then does nothing. It finds nothing, connects
// to nothing and answers no command.

import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";

const { devices, entities, states, networks } = JSON.parse(readFileSync(process.argv[2], "utf8"));
let id = 0;
const say = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);

const lines = createInterface({ input: process.stdin });
lines.once("line", () => {
  // The first line is Irori's hello. Its answers to these are not waited for: it takes them in
  // order, and a refused one shows as a device missing from the recording.
  for (const device of devices) say({ type: "describe_device", id: (id += 1), device });
  for (const entity of entities) say({ type: "describe_entity", id: (id += 1), entity });
  for (const { unique_id } of devices) {
    const target = { device: unique_id };
    say({ type: "set_availability", id: (id += 1), target, availability: "available" });
  }
  // Scanned just now, whenever it was captured.
  for (const network of networks ?? []) {
    if (network.scanned_at) network.scanned_at = new Date().toISOString();
  }
  if (networks) say({ type: "set_networks", networks });
  for (const report of states) say({ type: "state_report", report });
  say({ type: "set_health", health: "running" });
});
lines.on("line", (line) => {
  const { type, error } = JSON.parse(line);
  if (error) console.error(`Irori refused something: ${error}`);
  if (type === "ping") say({ type: "pong" });
});
lines.once("close", () => process.exit());
