// What the page works out without the browser. Tested by `extensions/files/tests/logic.test.mjs`.

/** The folder a path is in; the config folder itself is the empty path. */
export function parentOf(path) {
  return path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "";
}

export function nameOf(path) {
  return path.slice(path.lastIndexOf("/") + 1);
}

export function join(folder, name) {
  return folder ? `${folder}/${name}` : name;
}

/** Every folder on the way to `path`, outermost first. */
export function foldersTo(path) {
  const parts = path.split("/");
  return parts.slice(1).map((_, at) => parts.slice(0, at + 1).join("/"));
}

/** `path` for the address bar, and back. */
export function toAddress(path) {
  return path.split("/").map(encodeURIComponent).join("/");
}

export function fromAddress(address) {
  try {
    return decodeURIComponent(address).replace(/\/+$/, "");
  } catch {
    // Already decoded, and holding a "%" of its own.
    return address.replace(/\/+$/, "");
  }
}

/** The line that "line 6: this is not valid TOML" is about, or null. */
export function lineIn(error) {
  const found = /^line (\d+): /.exec(error);
  return found ? Number(found[1]) : null;
}

/** An error without the word that says what kind it is. */
export function plain(error) {
  const text = error.replace(/^changed: /, "");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** Where line `line` of `text` starts and ends. */
export function rangeOfLine(text, line) {
  const lines = text.split("\n");
  const at = Math.min(Math.max(line, 1), lines.length) - 1;
  const start = lines.slice(0, at).reduce((sum, one) => sum + one.length + 1, 0);
  return [start, start + lines[at].length];
}

/** Whether every line ends the way Windows ends one. A text field turns those into plain ones. */
export function endsLikeWindows(text) {
  return text.includes("\r\n") && !/(^|[^\r])\n/.test(text);
}

export function sizeInWords(bytes) {
  if (bytes < 1024) return `${bytes} bytes`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** Why a file can't be changed here, or null. */
export function whyViewOnly(path, access) {
  if (access !== "view") return null;
  return /^dashboards\//i.test(path)
    ? "View only. Dashboards are changed on their own page, which keeps their versions."
    : "View only. This file controls who can reach your home or its backups.";
}

/** What to know before deleting the file or folder at `path`. */
export function beforeDeleting(path, folder) {
  if (folder) return "Only an empty folder can be deleted.";
  const restore = "You can restore it from Deleted files.";
  return /^flows\/[^/]+\.json$/i.test(path)
    ? `Automations can't read this file. If an earlier version of this automation is still running, it stops. ${restore}`
    : restore;
}
