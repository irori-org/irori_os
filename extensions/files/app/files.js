// The Files page. It runs in Irori's sandboxed frame, so everything it knows comes over the bridge
// (`docs/specs/automations.md` §B4): the extension answers `rpc`, and Irori saves downloads.
// Names and contents of files are only ever set as text, never as HTML.

import * as logic from "./logic.js";

// ---- The bridge ------------------------------------------------------------------------

const waiting = new Map();
let asked = 0;

function call(op, args = null) {
  return new Promise((resolve, reject) => {
    const id = ++asked;
    waiting.set(id, { resolve, reject });
    parent.postMessage(JSON.stringify({ irori: 1, id, op, args }), "*");
  });
}

const ask = (method, params = {}) => call("rpc", { method: `files.${method}`, params });

addEventListener("message", (event) => {
  if (event.source !== parent || typeof event.data !== "string") return;
  const said = JSON.parse(event.data);
  if (said.irori !== 1) return;
  if (said.event === "theme") return look(said.value);
  if (said.event === "path") return void go(logic.fromAddress(said.value), false);
  const one = waiting.get(said.id);
  waiting.delete(said.id);
  if (said.error != null) one?.reject(new Error(said.error));
  else one?.resolve(said.value ?? null);
});

function look(theme) {
  const root = document.documentElement;
  for (const [name, value] of Object.entries(theme.tokens)) root.style.setProperty(name, value);
  root.dataset.theme = theme.dark ? "dark" : "light";
  root.dataset.motion = theme.reduced_motion ? "off" : "on";
}

// ---- Pieces ----------------------------------------------------------------------------

const $ = (id) => document.getElementById(id);

/** An element with properties and children; text children are text. */
function el(tag, props = {}, ...children) {
  const made = Object.assign(document.createElement(tag), props);
  made.append(...children.filter((child) => child != null));
  return made;
}

const button = (label, onclick, kind = "") =>
  el("button", { className: `btn small ${kind}`, onclick }, label);

const SHAPES = {
  folder: "M3 18.5v-13A1.5 1.5 0 0 1 4.5 4h4.6l2.2 2.5h8.2A1.5 1.5 0 0 1 21 8v10.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5Z",
  file: "M6 3h8l5 5v13H6ZM14 3v5h5",
  lock: "M6 11h12v9H6ZM8.5 11V8a3.5 3.5 0 0 1 7 0v3",
  bin: "M4 7h16M9 7V4h6v3M6.5 7l1 13h9l1-13",
};

function icon(shape) {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  const path = document.createElementNS(NS, "path");
  for (const [name, value] of Object.entries({
    viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", "stroke-width": "1.7",
    "stroke-linejoin": "round", "stroke-linecap": "round", "aria-hidden": "true",
  })) svg.setAttribute(name, value);
  path.setAttribute("d", SHAPES[shape]);
  svg.append(path);
  return svg;
}

const when = (seconds) =>
  new Date(seconds * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });

let quiet;
function say(text) {
  $("said").textContent = text;
  clearTimeout(quiet);
  quiet = setTimeout(() => ($("said").textContent = ""), 5000);
}

/** Runs what a button does, and says why when it doesn't work. */
const doing = (work) => async (event) => {
  // Not `disabled` while it works: that would take the keyboard's place on the page away.
  const pressed = event?.currentTarget;
  if (pressed?.ariaBusy === "true") return;
  if (pressed) pressed.ariaBusy = "true";
  try {
    await work();
  } catch (error) {
    say(logic.plain(error.message));
  } finally {
    if (pressed) pressed.ariaBusy = null;
  }
};

/** Answers the question on screen with "cancelled". */
let cancel = () => {};

/** Asks in a window of the page's own: the frame may not open the browser's. Answers the text
 *  typed (or true) when agreed, else null. A question still open is cancelled by the next one. */
function question({ title, text, value, yes, danger }) {
  const dialog = $("dialog");
  cancel();
  return new Promise((resolve) => {
    const field = value == null ? null : el("input", { type: "text", value, ariaLabel: title });
    const done = (answer) => {
      cancel = () => {};
      dialog.close();
      resolve(answer);
    };
    const agree = () => {
      if (!field) done(true);
      else if (field.value) done(field.value);
      else field.focus();
    };
    // The Enter that accepts a word while writing Japanese, say, is not an answer. Safari says so
    // only by the number.
    if (field) field.onkeydown = (event) => {
      if (event.key === "Enter" && !event.isComposing && event.keyCode !== 229) agree();
    };
    dialog.replaceChildren(
      el("h2", { id: "asks" }, title),
      el("p", { className: "muted" }, text),
      ...(field ? [field] : []),
      el("div", { className: "buttons" },
        el("button", { className: "btn", onclick: () => done(null) }, "Cancel"),
        el("button", { className: `btn ${danger ? "danger" : "primary"}`, onclick: agree }, yes)),
    );
    dialog.setAttribute("aria-labelledby", "asks");
    cancel = () => done(null);
    // Escape closes it as well. The browser says so a little later, when the next question may
    // already be open: that one isn't answered by it.
    dialog.onclose = () => dialog.open || cancel();
    dialog.showModal();
    field?.focus();
    if (field) field.setSelectionRange(0, (value.lastIndexOf(".") + 1 || value.length + 1) - 1);
  });
}

// ---- The list --------------------------------------------------------------------------

/** What each folder that was opened holds. */
const folders = new Map();
const unfolded = new Set([""]);
/** What is on the right: `{ path, folder }`, or `{ bin: true }`. */
let shown = { path: "", folder: true };
/** The text being edited, or null: `{ path, was, field, hash, windows }`. */
let editing = null;

const isChanged = () => editing != null && editing.field.value !== editing.was;

/** Tells Irori when there is text to lose, so it asks before it leaves this page. */
let told = false;
function tell() {
  if (isChanged() === told) return;
  told = !told;
  call("unsaved", { unsaved: told }).catch(() => {});
}

/** The folder new files go in. */
const here = () => (shown.bin ? "" : shown.folder ? shown.path : logic.parentOf(shown.path));

async function load(path) {
  try {
    folders.set(path, await ask("list", { path }));
  } catch (error) {
    folders.delete(path);
    unfolded.delete(path);
    throw error;
  }
}

async function refresh() {
  const before = JSON.stringify([...folders]);
  // A folder that is gone is folded up; without the config folder itself there is no list.
  await Promise.all([...unfolded].map((path) =>
    load(path).catch((error) => {
      if (path === "") throw error;
    })));
  // Left as it is when nothing changed: the press that brought the page into focus is on a row
  // of the list, and would be lost with it.
  if (JSON.stringify([...folders]) === before) return;
  draw();
  if (shown.folder && folders.has(shown.path)) {
    // A phone shows the list or the folder, and stays with the one it shows.
    const { classList } = document.body;
    const reading = classList.contains("reading");
    showFolder(shown.path);
    classList.toggle("reading", reading);
  }
}

/** One file or folder of a list, which opens when it is pressed. */
function rowOf(path, entry, ...more) {
  const note = entry.access === "locked" ? "locked"
    : entry.access === "view" && !entry.folder ? "view only"
    : editing?.path === path && isChanged() ? "not saved" : "";
  const row = el("button", { className: "row", title: entry.name, value: path },
    icon(entry.access === "locked" ? "lock" : entry.folder ? "folder" : "file"),
    el("span", { className: "name" }, entry.name),
    el("span", { className: "note" }, note), ...more);
  row.onclick = doing(() => press(path, entry));
  return row;
}

function draw() {
  const rows = [];
  const add = (folder, depth) => {
    const listing = folders.get(folder);
    for (const entry of listing?.entries ?? []) {
      const path = logic.join(folder, entry.name);
      const row = rowOf(path, entry);
      row.style.setProperty("--depth", depth);
      row.setAttribute("aria-current", String(shown.path === path));
      if (entry.folder && entry.access !== "locked") {
        row.setAttribute("aria-expanded", String(unfolded.has(path)));
      }
      rows.push(row);
      if (entry.folder && unfolded.has(path)) add(path, depth + 1);
    }
    if (listing?.more) {
      rows.push(el("p", { className: "muted" }, "This folder has more files than are shown."));
    }
  };
  add("", 0);
  const focused = document.activeElement?.closest?.("#tree .row")?.value;
  $("tree").replaceChildren(...rows);
  if (focused) rows.find((row) => row.value === focused)?.focus();
  $("bin").setAttribute("aria-current", String(shown.bin === true));
}

async function press(path, entry) {
  if (entry.access === "locked") return void (await go(path, true, entry));
  if (!entry.folder) return void (await go(path));
  // A folder folds when it is pressed while it is shown, and is shown otherwise. A phone with the
  // list on screen shows none.
  if (unfolded.has(path) && shown.path === path && document.body.classList.contains("reading")) {
    unfolded.delete(path);
    return draw();
  }
  await go(path);
}

/** The entry of `path`, from the list of its folder. */
function find(path) {
  if (path === "") return { name: "", folder: true, access: "edit" };
  return folders.get(logic.parentOf(path))?.entries
    .find((entry) => entry.name === logic.nameOf(path));
}

/** Counts what was asked to be shown: only the last of them is. */
let latest = 0;

/** Shows the file or folder at `path`. False when the person chose to stay with their changes, or
 *  opened something else meanwhile. `again` reads the file that is open once more. */
async function go(path, said = true, again = false) {
  const turn = ++latest;
  if (path === shown.path && editing && !again) return true;
  const stay = () => {
    if (!said && turn === latest) {
      void call("navigate", { path: logic.toAddress(shown.path ?? "") });
    }
    return false;
  };
  if (!(await mayLeave())) return stay();
  for (const folder of logic.foldersTo(path)) {
    unfolded.add(folder);
    // One that can't be read has nothing at `path`, which is said below.
    if (!folders.has(folder)) await load(folder).catch(() => {});
  }
  const entry = find(path);
  let render;
  try {
    if (!entry) {
      render = () => {
        showFolder("");
        if (path) say("There is no such file or folder.");
      };
    } else if (entry.access === "locked") render = () => showLocked(path);
    else if (entry.folder) {
      unfolded.add(path);
      await load(path);
      render = () => showFolder(path);
    } else {
      const file = await ask("read", { path });
      render = () => showFile(path, file);
    }
  } catch (error) {
    // In place of what was shown before, which is no longer what the list and the address say.
    render = () => show(path, [], el("div", { className: "page" },
      el("p", {}, `This can't be shown. ${logic.plain(error.message)}`)));
  }
  // The editor stayed in use while that loaded, so there may be new text in it.
  if (turn !== latest || !(await mayLeave())) return stay();
  if (turn !== latest) return false;
  shown = entry ? { path, folder: entry.folder } : { path: "", folder: true };
  if (said && entry) void call("navigate", { path: logic.toAddress(path) });
  render();
  draw();
  return true;
}

/** Whether what is typed may be let go. The editor stays the one being edited until something else
 *  is shown: what was going to replace it may still be cancelled, or fail. */
async function mayLeave() {
  if (!isChanged()) return true;
  const leave = await question({
    title: "Discard your changes?",
    text: `The changes to ${logic.nameOf(editing.path)} are not saved.`,
    yes: "Discard",
    danger: true,
  });
  // The text goes back to what is saved, so it isn't asked about again.
  if (leave && editing) {
    editing.field.value = editing.was;
    editing.field.oninput();
  }
  return leave != null;
}

// ---- What is on the right --------------------------------------------------------------

function show(title, actions, ...body) {
  editing = null;
  // What was said was about what was shown before.
  $("said").textContent = "";
  document.body.classList.toggle("reading", shown.bin === true || shown.path !== "");
  const back = el("button", { className: "btn small", id: "back" }, "Back");
  back.onclick = doing(async () => {
    if (!(await mayLeave())) return;
    latest++;
    document.body.classList.remove("reading");
    shown = { path: here(), folder: true };
    void call("navigate", { path: logic.toAddress(shown.path) });
    draw();
  });
  $("main").replaceChildren(
    el("header", {}, back, el("h2", {}, title), ...actions.filter(Boolean)), ...body);
  tell();
}

function showLocked(path) {
  show(path, [], el("div", { className: "page" },
    el("p", {}, "This holds passwords or keys, so it can't be opened, downloaded or changed here."),
    el("p", { className: "muted" },
      "Enter passwords and keys in the settings of the extension or device they belong to.")));
}

function showFolder(path) {
  const listing = folders.get(path);
  const full = find(path)?.access === "full";
  show(path || "Config folder", [
    listing?.writable && button("New file", newFile),
    listing?.writable && button("New folder", newFolder),
    listing?.writable && button("Upload", () => $("chosen").click()),
    full && button("Rename", doing(() => rename(path))),
    full && button("Delete", doing(() => remove(path, true)), "danger"),
  ], el("div", { className: "page" },
    listing?.entries.length
      ? el("div", { className: "list" }, ...listing.entries.map((entry) =>
          rowOf(logic.join(path, entry.name), entry, entry.folder ? null
            : el("span", { className: "note" },
                `${logic.sizeInWords(entry.size)}, ${when(entry.modified)}`))))
      : el("p", {}, "This folder is empty."),
    path === "" ? el("p", { className: "muted" },
      "These files hold what you told Irori about your home. Irori reads a changed file within a few seconds.") : null,
    /^dashboards(\/|$)/i.test(path) ? el("p", { className: "muted" },
      logic.whyViewOnly("dashboards/", "view")) : null));
}

/** Shows a file, as `files.read` answered it. */
function showFile(path, file) {
  const full = file.access === "full";
  const actions = [
    file.access !== "view" && button("Versions", doing(() => showVersions(path))),
    button("Download", doing(() => download(path))),
    full && button("Rename", doing(() => rename(path))),
    full && button("Delete", doing(() => remove(path, false)), "danger"),
  ];
  const view = logic.whyViewOnly(path, file.access);
  const note = view && el("div", { className: "bar" }, el("span", {}, view));
  if (file.text == null) {
    return show(path, actions, note ?? "", el("div", { className: "page" },
      file.picture ? el("img", { src: file.picture, alt: logic.nameOf(path) })
        : el("p", {}, "This file can't be shown here. You can download it."),
      el("p", { className: "muted" }, `${logic.sizeInWords(file.size)}, changed ${when(file.modified)}`)));
  }
  edit(path, file.text, file.hash, actions, note, file.access !== "view");
}

/** The editor. Lines don't wrap, so the numbers beside them stay true. */
function edit(path, text, hash, actions, note, writable) {
  const field = el("textarea", { value: text, readOnly: !writable, spellcheck: false, wrap: "off" });
  field.setAttribute("aria-label", `Text of ${logic.nameOf(path)}`);
  field.autocapitalize = "off";
  const numbers = el("pre", { ariaHidden: "true" });
  const bar = el("div", { className: "bar wrong", role: "alert", hidden: true });
  const save = button("Save", null, "primary");
  const mine = { path, field, was: field.value, hash, windows: logic.endsLikeWindows(text) };
  let changed = false;
  const count = () => {
    const lines = field.value.split("\n").length;
    if (numbers.dataset.lines !== String(lines)) {
      numbers.dataset.lines = lines;
      numbers.textContent = Array.from({ length: lines }, (_, at) => at + 1).join("\n");
    }
    if (changed !== isChanged()) {
      changed = isChanged();
      draw();
    }
    save.disabled = !changed && hash != null;
    tell();
  };
  field.oninput = count;
  field.onscroll = () => (numbers.scrollTop = field.scrollTop);

  const keep = async (over = false) => {
    if (save.disabled) return;
    const typed = field.value;
    save.disabled = true;
    bar.hidden = true;
    try {
      // "Save mine": in place of what is there now, which becomes a version.
      // One deleted meanwhile is made again; the save still refuses if something is there.
      if (over) mine.hash = (await ask("read", { path }).catch(() => ({}))).hash ?? null;
      const saved = await ask("save", {
        path,
        text: mine.windows ? typed.replaceAll("\n", "\r\n") : typed,
        hash: mine.hash,
      });
      Object.assign(mine, saved, { was: typed });
      hash = mine.hash;
      say("Saved. The version before it is under Versions.");
      await load(logic.parentOf(path));
      draw();
    } catch (error) {
      wrong(error.message);
    } finally {
      count();
    }
  };
  const wrong = (error) => {
    $("said").textContent = "";
    const line = logic.lineIn(error);
    const actions = error.startsWith("changed:")
      ? [
          button("Open the current file", doing(async () => {
            const turn = ++latest;
            const before = field.value;
            // What was typed stays on screen when there is no file to show instead.
            const file = await ask("read", { path });
            // Pressing this lets go of what was typed until then, and of nothing typed since or
            // opened since.
            const still = () => turn === latest && editing === mine;
            if (!still() || (field.value !== before && !(await mayLeave())) || !still()) return;
            showFile(path, file);
          })),
          button("Save mine", () => keep(true)),
        ]
      : line ? [button(`Go to line ${line}`, () => select(line))] : [];
    bar.replaceChildren(el("span", {}, `Not saved. ${logic.plain(error)}`), ...actions);
    bar.hidden = false;
  };
  const select = (line) => {
    field.focus();
    field.setSelectionRange(...logic.rangeOfLine(field.value, line));
    const height = parseFloat(getComputedStyle(field).lineHeight);
    field.scrollTop = Math.max(0, (line - 4) * height);
  };
  save.onclick = () => keep();
  field.onkeydown = (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "s") {
      event.preventDefault();
      if (writable) void keep();
    }
  };
  show(path, [...actions, writable && save], note ?? "", bar,
    el("div", { className: "editor" }, numbers, field));
  editing = mine;
  count();
}

// ---- Versions and the bin --------------------------------------------------------------

async function showVersions(path) {
  const turn = ++latest;
  if (!(await mayLeave())) return;
  const { versions } = await ask("versions", { path });
  // As in `go`: text may have been typed while they loaded.
  if (turn !== latest || !(await mayLeave()) || turn !== latest) return;
  // Something else than the file itself, to an upload that is still underway.
  shown = { ...shown };
  show(`Versions of ${path}`, [button("Back to the file", doing(() => go(path)))],
    keptList(versions, "There are no earlier versions yet. One is kept each time the file is changed here.",
      (kept) => when(kept.at), async () => {
        if (await go(path)) say("Restored. What the file held before is now a version too.");
      }, () => showVersions(path)));
}

async function showBin() {
  const turn = ++latest;
  if (!(await mayLeave())) return;
  const { deleted, days } = await ask("bin");
  if (turn !== latest || !(await mayLeave()) || turn !== latest) return;
  shown = { bin: true };
  void call("navigate", { path: "" });
  show("Deleted files", [], el("div", { className: "page" }, el("p", { className: "muted" },
    `Files deleted here are kept for ${days} days, or until the bin holds more than 100 MB.`)),
    keptList(deleted, "There are no deleted files.", (kept) => `${kept.path}, deleted ${when(kept.at)}`,
      async (path) => {
        if (await go(path)) say("Restored.");
      }, showBin));
  draw();
}

function keptList(list, none, label, restored, again) {
  const preview = el("pre", { className: "preview", hidden: true });
  const items = list.map((kept) => el("li", {},
    el("span", { className: "what" }, label(kept),
      el("span", { className: "muted" }, ` (${logic.sizeInWords(kept.size)})`)),
    button("Show", doing(async () => {
      const { text } = await ask("kept", { id: kept.id });
      preview.textContent = text ?? "This can't be shown as text.";
      preview.hidden = false;
      preview.scrollIntoView({ block: "nearest" });
    })),
    button("Restore", doing(async () => {
      const { path } = await ask("restore", { id: kept.id, path: kept.path });
      await refresh();
      await restored(path);
    })),
    button("Delete permanently", doing(async () => {
      const sure = await question({
        title: "Delete permanently?",
        text: `${label(kept)}. This can't be undone.`,
        yes: "Delete permanently",
        danger: true,
      });
      if (!sure) return;
      await ask("forget", { id: kept.id, path: kept.path });
      await again();
    }), "danger")));
  return el("div", { className: "page" },
    items.length ? el("ul", { className: "kept" }, ...items) : el("p", {}, none), preview);
}

// ---- Changes to files ------------------------------------------------------------------

const inWords = (folder) => (folder ? `In ${folder}` : "In the config folder");

const newFile = doing(async () => {
  if (!(await mayLeave())) return;
  const folder = here();
  const name = await question({
    title: "New file", text: inWords(folder), value: "", yes: "Create",
  });
  if (!name) return;
  const path = logic.join(folder, name.trim());
  // An empty JSON file is not valid JSON.
  await ask("save", { path, text: /\.json$/i.test(path) ? "{}\n" : "" });
  await load(folder);
  await go(path);
});

const newFolder = doing(async () => {
  const folder = here();
  const name = await question({
    title: "New folder", text: inWords(folder), value: "", yes: "Create",
  });
  if (!name) return;
  const path = logic.join(folder, name.trim());
  await ask("make_folder", { path });
  await load(folder);
  await go(path);
});

async function rename(path) {
  if (!(await mayLeave())) return;
  const to = await question({
    title: "Rename", text: path, value: logic.nameOf(path), yes: "Rename",
  });
  if (!to || to === logic.nameOf(path)) return;
  const before = shown;
  const renamed = await ask("rename", { path, to });
  for (const known of [...unfolded]) {
    if (known === path || known.startsWith(`${path}/`)) {
      unfolded.delete(known);
      folders.delete(known);
    }
  }
  await load(logic.parentOf(path));
  if (shown === before) await go(renamed.path);
  else draw();
}

async function remove(path, folder) {
  // The bin gets what is saved, so text that isn't is asked about first.
  if (!(await mayLeave())) return;
  const sure = await question({
    title: `Delete ${logic.nameOf(path)}?`,
    text: logic.beforeDeleting(path, folder),
    yes: "Delete",
    danger: true,
  });
  if (!sure) return;
  await ask("delete", { path });
  unfolded.delete(path);
  await load(logic.parentOf(path));
  // Another file may have been opened meanwhile. Text typed meanwhile is asked about by `go`, and
  // can still be saved as a new file.
  if (shown.path === path) await go(logic.parentOf(path));
  else draw();
  say(folder ? "Deleted the folder." : "Deleted. You can restore it from Deleted files.");
}

/** A file's bytes as base64. */
const base64 = (blob) => new Promise((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => resolve(reader.result.slice(reader.result.indexOf(",") + 1));
  reader.onerror = () => reject(new Error("this file could not be read"));
  reader.readAsDataURL(blob);
});

async function download(path) {
  const parts = [];
  let mark = null;
  let size = 0;
  let got = 0;
  do {
    const part = await ask("download", { path, offset: got, mark });
    ({ mark, size } = part);
    const bytes = Uint8Array.from(atob(part.data), (c) => c.charCodeAt(0));
    if (!bytes.length && got < size) throw new Error("the file could not be read whole");
    parts.push(bytes);
    got += bytes.length;
    if (size > got) say(`Downloading: ${Math.floor((got / size) * 100)}%`);
  } while (got < size);
  await call("download", { name: logic.nameOf(path), data: await base64(new Blob(parts)) });
}

async function upload(files, folder) {
  const before = shown;
  const done = [];
  const failed = [];
  for (const file of files) {
    const path = logic.join(folder, file.name);
    let id = null;
    try {
      const begun = await ask("upload_begin", { path, size: file.size });
      id = begun.id;
      const replace = begun.exists && await question({
        title: `Replace ${file.name}?`,
        text: "A file already has this name. What it holds now is kept as a version.",
        yes: "Replace",
      });
      if (begun.exists && !replace) {
        await ask("upload_cancel", { id });
        continue;
      }
      for (let at = 0; at < file.size; at += begun.part) {
        say(`Uploading ${file.name}: ${Math.floor((at / file.size) * 100)}%`);
        await ask("upload_part", { id, offset: at, data: await base64(file.slice(at, at + begun.part)) });
      }
      await ask("upload", { id, path, replace: replace === true });
      done.push(path);
    } catch (error) {
      failed.push(`${file.name}: ${logic.plain(error.message)}`);
      if (id) await ask("upload_cancel", { id }).catch(() => {});
    }
  }
  unfolded.add(folder);
  await refresh();
  if (done.length) {
    // The page stayed in use meanwhile: what the person opened or typed since stays.
    if (shown === before && !isChanged()) await go(done.at(-1), true, true);
    say(done.length === 1 ? `Uploaded ${logic.nameOf(done[0])}.` : `Uploaded ${done.length} files.`);
  }
  if (failed.length) say(`Not uploaded. ${failed.join(" ")}`);
}

const send = (files, folder) => doing(async () => {
  if (files.length && (await mayLeave())) await upload(files, folder);
})();

// ---- Starting --------------------------------------------------------------------------

$("bin").append(icon("bin"), el("span", { className: "name" }, "Deleted files"));
$("bin").onclick = doing(showBin);
$("new-file").onclick = newFile;
$("new-folder").onclick = newFolder;
$("upload").onclick = () => $("chosen").click();
$("chosen").onchange = (event) => {
  const files = [...event.target.files];
  // The same file can be chosen again.
  event.target.value = "";
  void send(files, here());
};
// Anywhere on the page: a file dropped beside the list would otherwise replace the page.
addEventListener("dragover", (event) => {
  event.preventDefault();
  $("tree").classList.add("dropping");
});
addEventListener("dragleave", () => $("tree").classList.remove("dropping"));
addEventListener("drop", (event) => {
  event.preventDefault();
  $("tree").classList.remove("dropping");
  void send([...event.dataTransfer.files], here());
});
// Irori or another window may have changed the files meanwhile.
addEventListener("focus", () => void refresh().catch(() => {}));

try {
  const hello = await call("hello");
  look(hello.theme);
  await load("");
  await go(logic.fromAddress(hello.path), false);
} catch (error) {
  $("main").replaceChildren(el("div", { className: "page" },
    el("p", {}, `The files can't be shown. ${logic.plain(error.message)}`)));
  call("log", String(error.stack));
}
