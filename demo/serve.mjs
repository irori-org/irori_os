// Serves `dist/` on this machine the way its host does, to try it before it is published:
//
//     node demo/serve.mjs [port]
//
// Two things a plainer file server leaves out: an address with no file gets `404.html`, so
// reloading a page such as `/devices` works, and any page may read the files. A dashboard needs
// the second: it runs in a sandboxed frame, which is another origin to the browser.

import { createReadStream } from "node:fs";
import { stat } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, normalize } from "node:path";

const root = join(import.meta.dirname, "dist");
const port = Number(process.argv[2] ?? 8570);
const TYPES = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".wasm": "application/wasm",
  ".webmanifest": "application/manifest+json",
};

/** The file for what a request asks, or null. `normalize` on a path from `/` can't climb out of
    it. */
async function find(asked) {
  try {
    const address = asked.split("?")[0];
    const path = join(root, normalize(decodeURIComponent(address)));
    const file = address.endsWith("/") ? join(path, "index.html") : path;
    return (await stat(file)).isFile() ? file : null;
  } catch {
    return null;
  }
}

createServer(async (request, response) => {
  const found = await find(request.url);
  const file = found ?? join(root, "404.html");
  response.writeHead(found ? 200 : 404, {
    "content-type": TYPES[extname(file)] ?? "application/octet-stream",
    "access-control-allow-origin": "*",
    "cache-control": "no-cache",
  });
  createReadStream(file).on("error", () => response.end()).pipe(response);
}).listen(port, "127.0.0.1", () => console.log(`http://127.0.0.1:${port}/`));
