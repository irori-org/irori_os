// "Try Irori": the dashboards of the faked server (`crates/irori/src/server/dashboards.rs`).
//
// They are kept in this page, so a reload brings back the recorded ones. Irori serves a
// dashboard's files from an address of its own. Here only the recorded dashboard has one, in the
// build: any other page is put together from its files and framed from the browser's memory.
// `fake.js` uses this.
const demoBoards = (recorded, page) => {
  "use strict";

  const { origin, address, user, deleted } = page;
  const SCRIPT = "/irori/v1/irori.js";
  const UNNAMED = "Dashboard";
  const BLANK = {
    dashboard: { name: UNNAMED, bridge: 1, theme: "auto", entities: [], control: [], people: [] },
    files: { "index.html": "<!doctype html>\n<title>Dashboard</title>\n" },
  };
  /** By id: `saved` with its `version`, the kept `versions`, and the assistant's `draft`. */
  const boards = new Map();
  for (const entry of recorded["/api/dashboards"]) {
    const { dashboard, files, version } = recorded[`/api/dashboards/${entry.id}`];
    boards.set(entry.id, { saved: { dashboard, files }, version, versions: [], draft: null, src: entry.src });
  }

  // --- The page -----------------------------------------------------------------------------

  const TYPES = { css: "text/css", js: "text/javascript", mjs: "text/javascript", svg: "image/svg+xml", json: "application/json" };
  const inData = (path, text) =>
    `data:${TYPES[path.split(".").pop()] ?? "text/plain"};charset=utf-8,${encodeURIComponent(text)}`;
  const bare = (path) => path.replace(/^\.\//, "");

  /** A script with what it imports at an address the frame can reach. */
  function script(files, text, depth = 0) {
    return text.replace(/(\bfrom\s*|\bimport\s*\(?\s*)(["'])([^"'\n]+)\2/g, (whole, before, quote, path) => {
      if (path === SCRIPT) return `${before}${quote}${origin}${SCRIPT}${quote}`;
      const file = files[bare(path)];
      if (file === undefined || depth > 8) return whole;
      return `${before}${quote}${inData(path, script(files, file, depth + 1))}${quote}`;
    });
  }

  /** What Irori lets a dashboard load (`page_csp` in `crates/irori/src/server/apps.rs`): its own
      files and nothing from elsewhere. Here its files are in the page itself. */
  const POLICY =
    `default-src ${origin} data:; script-src ${origin} data: 'unsafe-inline'; ` +
    `style-src ${origin} data: 'unsafe-inline'; img-src ${origin} data:; connect-src ${origin}`;

  /** A dashboard's page with its files written into it. */
  function whole(files) {
    const attribute = (tag, name) => new RegExp(`\\s${name}\\s*=\\s*["']([^"']*)["']`, "i").exec(tag)?.[1];
    const inline = (text) => text.replace(/<\/script/gi, "<\\/script");
    return files["index.html"]
      .replace(/<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi, (tag, attributes, body) => {
        const src = attribute(tag.slice(0, tag.indexOf(">")), "src");
        if (src === SCRIPT) return tag.replace(SCRIPT, `${origin}${SCRIPT}`);
        const text = src === undefined ? body : files[bare(src)];
        if (text === undefined) return tag;
        const kept = attributes.replace(/\s(src|defer|async)(\s*=\s*["'][^"']*["'])?/gi, "");
        return `<script${kept}>${inline(script(files, text))}<\/script>`;
      })
      .replace(/<link\b[^>]*>/gi, (tag) => {
        const file = files[bare(attribute(tag, "href") ?? "")];
        return file !== undefined && /stylesheet/i.test(tag) ? `<style>${file}</style>` : tag;
      })
      .replace(/(<(?:img|image|use|source)\b[^>]*\s(?:src|href)\s*=\s*["'])([^"'#]+)/gi, (all, before, path) =>
        files[bare(path)] === undefined ? all : before + inData(path, files[bare(path)]))
      .replace(/^\s*(<!doctype[^>]*>)?/i, (start) => `${start}<meta http-equiv="Content-Security-Policy" content="${POLICY}">`);
  }

  // One address for as long as the files are the same: the page draws a new one again. The page
  // adds `?draft=1` to a draft's, which only an address that ends in `#` still opens with.
  const addresses = new WeakMap();
  function framed(files) {
    if (!addresses.has(files)) addresses.set(files, `${address(whole(files))}#`);
    return addresses.get(files);
  }

  // --- What is kept ---------------------------------------------------------------------------

  /** What is wrong with a dashboard's description or files, or null
      (`crates/irori-types/src/dashboard.rs`). */
  function wrong({ dashboard, files }) {
    if (!dashboard?.name?.trim()) return "`name` must not be empty";
    if (dashboard.name.length > 80) return "`name` must be at most 80 characters";
    if ((dashboard.description ?? "").length > 200) return "`description` must be at most 200 characters";
    if (!/^[\d\s.,+\-eEMmLlHhVvCcSsQqTtAaZz]*$/.test(dashboard.icon ?? "") || (dashboard.icon ?? "").length > 2000) {
      return "`icon` must be SVG path data only, like \"M4 20h16M12 4v12\": path commands and numbers";
    }
    if (!files?.["index.html"]) return "a dashboard needs an `index.html`";
    return null;
  }

  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

  function write(board, kept) {
    if (board.saved && board.version > 0 && same(board.saved, kept)) return board.version;
    board.saved = structuredClone(kept);
    board.version += 1;
    delete board.src;
    board.versions.unshift({ version: board.version, saved_at: new Date().toISOString(), by: user, kept: board.saved });
    board.versions.length = Math.min(board.versions.length, 20);
    return board.version;
  }

  function entry(id, board) {
    const { dashboard, files } = board.saved ?? board.draft;
    return {
      ...dashboard,
      id,
      version: board.saved ? board.version : 0,
      saved: !!board.saved,
      src: board.src ?? framed(files),
      ...(board.draft && { draft: board.draft.n }),
    };
  }

  function free() {
    for (;;) {
      const [first, ...rest] = crypto.getRandomValues(new Uint8Array(10));
      const id = String.fromCharCode(97 + (first % 26)) + rest.map((byte) => (byte % 36).toString(36)).join("");
      if (!boards.has(id)) return id;
    }
  }

  const said = (body, status = 200) => ({ body, status });
  const refused = (status, error) => ({ body: { error }, status });
  const DONE = { body: null, status: 204 };

  /** Answers a request to `/api/dashboards…`, or null for one there is not. */
  function answer(method, path, body) {
    const [, id, what, number, restore] =
      /^\/api\/dashboards(?:\/([a-z0-9_]+)(?:\/(draft|versions)(?:\/(\d+)(\/restore))?)?)?$/.exec(path) ?? [];
    if (id === undefined) {
      if (path !== "/api/dashboards") return null;
      if (method === "GET") return said([...boards].map(([one, board]) => entry(one, board)));
      if (method !== "POST") return null;
      const made = free();
      boards.set(made, { saved: null, version: 0, versions: [], draft: { n: 0, ...structuredClone(BLANK) } });
      return said({ id: made }, 201);
    }
    const board = boards.get(id);
    const none = refused(404, `there is no dashboard \`${id}\``);
    const remove = () => {
      boards.delete(id);
      deleted(id);
    };
    switch (`${method} ${what ?? ""}${restore ?? ""}`) {
      case "GET ":
        return board?.saved ? said({ ...board.saved, version: board.version }) : none;
      case "GET versions":
        return board?.saved ? said(board.versions.map(({ kept, ...version }) => version)) : none;
      case "GET draft":
        if (!board?.draft) return refused(404, `there is no draft of the dashboard \`${id}\``);
        return said({ ...board.draft, src: framed(board.draft.files) });
      case "PUT ": {
        const why = wrong(body);
        if (why) return refused(422, why);
        const kept = { dashboard: body.dashboard, files: body.files };
        const to = board ?? { saved: null, version: 0, versions: [], draft: null };
        boards.set(id, to);
        const version = write(to, kept);
        to.draft = null;
        return said({ version, warnings: [] });
      }
      case "PATCH ": {
        if (!board || (!board.saved && !board.draft?.n)) return none;
        const change = ({ dashboard, files }) => ({
          dashboard: { ...dashboard, name: (body.name ?? dashboard.name).trim(), icon: (body.icon ?? dashboard.icon ?? "").trim() },
          files,
        });
        const why = wrong(change(board.saved ?? board.draft));
        if (why) return refused(422, why);
        const version = board.saved ? write(board, change(board.saved)) : undefined;
        if (board.draft?.n) board.draft = { n: board.draft.n, ...change(board.draft) };
        return said({ version });
      }
      case "DELETE ":
        if (!board?.saved) return none;
        remove();
        return DONE;
      case "DELETE draft":
        if (board) board.draft = null;
        if (board && !board.saved) remove();
        return DONE;
      case "POST versions/restore": {
        const kept = board?.versions.find(({ version }) => version === Number(number))?.kept;
        if (!kept) return refused(404, `dashboard \`${id}\` has no version ${number}`);
        return said({ version: write(board, kept) });
      }
      default:
        return null;
    }
  }

  return {
    answer,
    /** The dashboard as its chat finds it: the draft if there is one, else what is saved. */
    now(id) {
      const board = boards.get(id);
      if (!board) return null;
      const { dashboard, files } = board.draft ?? board.saved;
      return { dashboard, files, fresh: !board.saved && board.draft.n === 0 };
    },
    /** Keeps what the assistant wrote as the draft. Answers its number, or says what is wrong. */
    propose(id, kept) {
      const board = boards.get(id);
      if (!board) return { why: `the dashboard \`${id}\` was deleted` };
      const why = wrong(kept);
      if (why) return { why };
      board.draft = { n: (board.draft?.n ?? 0) + 1, ...structuredClone(kept) };
      return { n: board.draft.n };
    },
  };
};
