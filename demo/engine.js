// "Try Irori": what the Automations extension runs in.
//
// The engine is the extension's own, compiled for the browser (`automations/`). An installed Irori
// runs it as a process. Here this script starts it, gives it files, a clock and chance, and stands
// in for the core at the other end of its pipe (`crates/irori-core/src/engine.rs`). What it is told
// and what it asks are the lines of JSON it exchanges with a real core.
//
// `fake.js` uses this.
const demoEngine = (load, irori) => {
  "use strict";

  /** How often the engine looks at its clock, in milliseconds. */
  const TICK = 200;
  /** How often the engine and the home answer each other before the page gets a turn. A flow that
      triggers itself never comes to an end, and would stop the page. */
  const ROUNDS = 50;
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();

  // --- WASI: the few things of an operating system the engine uses ------------------------------

  const [OK, BADF, EXIST, INVAL, ISDIR, NOENT, NOTDIR, NOSYS] = [0, 8, 20, 28, 31, 44, 54, 52];
  const [DIRECTORY, FILE] = [3, 4];
  const ROOT = 3;

  /** An operating system with files in memory. `memory` answers the engine's memory. */
  function system(memory, { files, env }) {
    /** Every file and folder by its path, without a slash at either end. */
    const nodes = new Map([["", { folder: true, changed: 0n }]]);
    const open = new Map([[ROOT, { path: "", node: nodes.get("") }]]);
    let last = ROOT;
    let stamp = 0n;

    const view = () => new DataView(memory().buffer);
    const bytes = (at, length) => new Uint8Array(memory().buffer, at, length);
    const nanoseconds = () => BigInt(Math.round(Date.now())) * 1_000_000n;
    /** Two changes in the same millisecond are still two times: the engine looks for edits by them. */
    const touch = (node) => {
      stamp = stamp >= nanoseconds() ? stamp + 1n : nanoseconds();
      node.changed = stamp;
    };
    const parent = (path) => path.slice(0, Math.max(0, path.lastIndexOf("/")));
    const add = (path, node) => {
      touch(node);
      nodes.set(path, node);
      return node;
    };
    const folders = (path) => {
      if (nodes.has(path)) return;
      folders(parent(path));
      add(path, { folder: true });
    };
    for (const [path, text] of Object.entries(files)) {
      folders(parent(path));
      add(path, { data: encoder.encode(text) });
    }

    /** The path a call names, from the folder `fd`. */
    const named = (fd, at, length) =>
      [...(open.get(fd)?.path ?? "").split("/"), ...decoder.decode(bytes(at, length)).split("/")]
        .filter((part) => part && part !== ".").join("/");
    const inside = (path) => [...nodes.keys()].filter((one) => one && parent(one) === path);

    function stat(at, node) {
      const to = view();
      bytes(at, 64).fill(0);
      to.setUint8(at + 16, node.folder ? DIRECTORY : FILE);
      to.setBigUint64(at + 24, 1n, true);
      to.setBigUint64(at + 32, BigInt(node.data?.length ?? 0), true);
      for (const time of [40, 48, 56]) to.setBigUint64(at + time, node.changed, true);
      return OK;
    }
    /** The pieces of memory a read or a write is spread over. */
    const pieces = (at, count) => Array.from({ length: count }, (_, i) =>
      bytes(view().getUint32(at + i * 8, true), view().getUint32(at + i * 8 + 4, true)));
    const said = (at, value) => {
      view().setUint32(at, value, true);
      return OK;
    };
    const variables = Object.entries(env).map(([name, value]) => encoder.encode(`${name}=${value}\0`));

    return {
      environ_sizes_get: (count, size) =>
        said(count, variables.length) || said(size, variables.reduce((sum, { length }) => sum + length, 0)),
      environ_get(list, text) {
        for (const variable of variables) {
          view().setUint32(list, text, true);
          bytes(text, variable.length).set(variable);
          list += 4;
          text += variable.length;
        }
        return OK;
      },
      clock_time_get(_clock, _precision, at) {
        view().setBigUint64(at, nanoseconds(), true);
        return OK;
      },
      random_get(at, length) {
        // It gives at most 65536 bytes at once.
        for (let from = 0; from < length; from += 65536) {
          const some = new Uint8Array(Math.min(65536, length - from));
          crypto.getRandomValues(some);
          bytes(at + from, some.length).set(some);
        }
        return OK;
      },
      // Nothing waits in a page: the engine is asked again later.
      poll_oneoff: (_in, _out, _count, done) => said(done, 0),
      sched_yield: () => OK,
      proc_exit(code) {
        throw new Error(`the engine ended with ${code}`);
      },

      fd_prestat_get(fd, at) {
        if (fd !== ROOT) return BADF;
        view().setUint8(at, 0);
        return said(at + 4, 1);
      },
      fd_prestat_dir_name(fd, at) {
        if (fd !== ROOT) return BADF;
        bytes(at, 1)[0] = 47;
        return OK;
      },
      fd_fdstat_get(fd, at) {
        const file = open.get(fd);
        if (!file && fd > 2) return BADF;
        bytes(at, 24).fill(0);
        view().setUint8(at, file ? (file.node.folder ? DIRECTORY : FILE) : 2);
        view().setBigUint64(at + 8, ~0n & 0x1fffffffn, true);
        view().setBigUint64(at + 16, ~0n & 0x1fffffffn, true);
        return OK;
      },
      fd_filestat_get: (fd, at) => (open.has(fd) ? stat(at, open.get(fd).node) : BADF),
      fd_sync: () => OK,
      fd_close: (fd) => (open.delete(fd) ? OK : BADF),
      fd_read(fd, at, count, done) {
        const file = open.get(fd);
        if (!file) return BADF;
        if (file.node.folder) return ISDIR;
        let read = 0;
        for (const piece of pieces(at, count)) {
          const some = file.node.data.subarray(file.at, file.at + piece.length);
          piece.set(some);
          file.at += some.length;
          read += some.length;
        }
        return said(done, read);
      },
      fd_write(fd, at, count, done) {
        const all = pieces(at, count);
        const length = all.reduce((sum, piece) => sum + piece.length, 0);
        const file = open.get(fd);
        if (fd === 1 || fd === 2) {
          console.warn(all.map((piece) => decoder.decode(piece)).join("").trimEnd());
          return said(done, length);
        }
        if (!file || file.node.folder) return BADF;
        const { node } = file;
        if (file.append) file.at = node.data.length;
        const data = new Uint8Array(Math.max(node.data.length, file.at + length));
        data.set(node.data);
        for (const piece of all) {
          data.set(piece, file.at);
          file.at += piece.length;
        }
        node.data = data;
        touch(node);
        return said(done, length);
      },
      fd_readdir(fd, at, length, cookie, done) {
        const folder = open.get(fd);
        if (!folder?.node.folder) return NOTDIR;
        let used = 0;
        // What doesn't fit is cut off, and asked for again.
        const put = (from) => {
          const some = from.subarray(0, length - used);
          bytes(at + used, some.length).set(some);
          used += some.length;
        };
        inside(folder.path).slice(Number(cookie)).every((path, i) => {
          const name = encoder.encode(path.slice(path.lastIndexOf("/") + 1));
          const entry = new DataView(new ArrayBuffer(24));
          entry.setBigUint64(0, cookie + BigInt(i) + 1n, true);
          entry.setUint32(16, name.length, true);
          entry.setUint8(20, nodes.get(path).folder ? DIRECTORY : FILE);
          put(new Uint8Array(entry.buffer));
          put(name);
          return used < length;
        });
        return said(done, used);
      },

      path_filestat_get(fd, _follow, name, length, at) {
        const node = nodes.get(named(fd, name, length));
        return node ? stat(at, node) : NOENT;
      },
      path_open(fd, _follow, name, length, how, _rights, _inherited, flags, opened) {
        const path = named(fd, name, length);
        const [create, folder, fresh, empty] = [1, 2, 4, 8].map((flag) => !!(how & flag));
        let node = nodes.get(path);
        if (node && create && fresh) return EXIST;
        if (node && folder && !node.folder) return NOTDIR;
        if (!node) {
          if (!create || !nodes.get(parent(path))?.folder) return NOENT;
          node = add(path, { data: new Uint8Array() });
        } else if (empty && !node.folder) {
          node.data = new Uint8Array();
          touch(node);
        }
        last += 1;
        open.set(last, { path, node, at: 0, append: !!(flags & 1) });
        return said(opened, last);
      },
      path_create_directory(fd, name, length) {
        const path = named(fd, name, length);
        if (nodes.has(path)) return EXIST;
        if (!nodes.get(parent(path))?.folder) return NOENT;
        add(path, { folder: true });
        return OK;
      },
      path_unlink_file(fd, name, length) {
        const path = named(fd, name, length);
        if (nodes.get(path)?.folder) return ISDIR;
        return nodes.delete(path) ? OK : NOENT;
      },
      path_rename(fd, from, fromLength, toFd, to, toLength) {
        const [old, path] = [named(fd, from, fromLength), named(toFd, to, toLength)];
        const node = nodes.get(old);
        if (!node) return NOENT;
        // The engine renames files only.
        if (node.folder || nodes.get(path)?.folder) return INVAL;
        nodes.delete(old);
        nodes.set(path, node);
        return OK;
      },
    };
  }

  // --- The pipe between the engine and the core -------------------------------------------------

  /** The engine's own functions, once it runs. */
  let engine = null;
  /** Lines it has not been given yet. */
  let waiting = [];
  let working = false;
  const asked = new Map();
  let asks = 0;

  function hear(message) {
    waiting.push(message);
    work();
  }

  /** Lets the engine do what there is to do, and does what it asks, until neither has anything
      left, or it is the page's turn: the next tick goes on from there. What it asks can change the home, which comes back in here: that waits its turn. */
  function work() {
    if (!engine || working) return;
    working = true;
    try {
      for (let idle = 0, round = 0; idle < 2 && round < ROUNDS; round += 1) {
        for (const message of waiting.splice(0)) {
          const line = encoder.encode(`${JSON.stringify(message)}\n`);
          const at = engine.room(line.length);
          new Uint8Array(engine.memory.buffer, at, line.length).set(line);
          engine.hear(at, line.length);
          idle = 0;
        }
        const length = engine.work();
        idle = length ? 0 : idle + 1;
        if (length) take(length);
      }
    } catch (error) {
      // It has ended, as a process would. Reloading the page starts it again.
      console.error(error);
      engine = null;
      for (const { fail } of asked.values()) fail(gone());
      asked.clear();
    } finally {
      working = false;
    }
  }

  /** The end of a line the engine has not finished. */
  let rest = new Uint8Array();
  function take(length) {
    const said = new Uint8Array(rest.length + length);
    said.set(rest);
    said.set(new Uint8Array(engine.memory.buffer, engine.say(), length), rest.length);
    engine.taken();
    const end = said.lastIndexOf(10) + 1;
    rest = said.slice(end);
    for (const line of decoder.decode(said.subarray(0, end)).split("\n")) {
      if (line) answer(JSON.parse(line));
    }
  }

  // --- The core's side --------------------------------------------------------------------------

  const DOES = {
    get_registry: () => irori.registry(),
    get_states: () => irori.states(),
    get_history: ({ entities, since }) => Object.fromEntries(entities.map((id) =>
      [id, irori.dayOf(id).filter(({ last_updated }) => Date.parse(last_updated) >= Date.parse(since))])),
    subscribe: () => null,
    get_reach: ({ user }) => irori.reach(user),
    call_service: ({ entity_id, command, data, run_id, run_name, parent_id }) =>
      irori.call({ entity_id, command, data }, { type: "automation", extension: "automations", run_id }, parent_id, run_name),
    ask_extension: ({ extension, method, params }) => irori.askExtension(extension, method, params),
  };

  function answer(message) {
    const { type, id, value, error } = message;
    if (type === "app_answer") {
      const { done, fail } = asked.get(id) ?? {};
      asked.delete(id);
      if (error == null) done?.(value ?? null);
      else fail?.(new Error(error));
    } else if (DOES[type]) {
      try {
        waiting.push({ type: "answer", id, value: DOES[type](message) });
      } catch (why) {
        waiting.push({ type: "answer", id, error: why.message });
      }
    }
  }

  const gone = () => Object.assign(new Error("the automations extension is not running"), { status: 503 });

  async function start() {
    const { program, flows } = await load();
    const files = Object.fromEntries(Object.entries(flows).map(([id, flow]) =>
      [`config/flows/${id}.json`, JSON.stringify(flow, null, 2)]));
    let exports;
    const wasi = system(() => exports.memory, {
      files, env: { IRORI_CONFIG_DIR: "/config", IRORI_EXTENSION_DATA: "/data" },
    });
    const missing = { get: (all, name) => all[name] ?? (() => NOSYS) };
    ({ instance: { exports } } = await WebAssembly.instantiate(program, {
      wasi_snapshot_preview1: new Proxy(wasi, missing),
    }));
    if (!exports.start()) throw new Error("the engine did not start");
    engine = exports;
    waiting = [];
    hear({ type: "hello", settings: {} });
    const tick = () => {
      if (!engine) return;
      work();
      setTimeout(tick, TICK);
    };
    setTimeout(tick, TICK);
  }

  /** Starts it once. A start that failed is tried again by the next that needs it. */
  let starting = null;
  const started = () => {
    starting ??= start().catch((error) => {
      starting = null;
      throw error;
    });
    return starting;
  };

  return {
    started,
    /** Asks it what its page asks. Throws what it says is wrong. */
    async ask(method, params) {
      await started().catch((error) => {
        console.error(error);
        throw gone();
      });
      if (!engine) throw gone();
      asks += 1;
      const id = asks;
      return new Promise((done, fail) => {
        asked.set(id, { done, fail });
        hear({ type: "app_request", id, method, params, caller: { owner: true } });
      });
    },
    /** Tells it that an entity changed. Before it has started it reads the home itself. */
    changed(before, after) {
      if (engine) hear({ type: "state_changed", entity_id: after.entity_id, old_state: before, new_state: after });
    },
    /** Tells it that the home did: a device, a room, where it is. */
    homeChanged() {
      if (engine) hear({ type: "registry_changed" });
    },
  };
};
