// irori.js: the bridge between a dashboard's page and Irori, version 1.
// Specification: docs/specs/dashboards.md. Authors' guide: /irori/v1/guide.md.
//
// The page runs in a sandboxed frame inside Irori. It has no cookie and cannot call Irori's API
// itself. Every question goes to the shell around it with postMessage, and the shell answers
// only for the entities the dashboard's dashboard.toml names.

const BRIDGE = 1;

let nextId = 1;
const waiting = new Map();
const listeners = new Map();
let greeting = null;

function post(message) {
  // The shell's origin is the server's own; the frame's is opaque, so there is no name to use.
  parent.postMessage(JSON.stringify(message), "*");
}

function ask(op, args) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    waiting.set(id, { resolve, reject });
    post({ irori: BRIDGE, id, op, args: args === undefined ? null : args });
  });
}

function applyTheme(theme) {
  if (!theme) return;
  const root = document.documentElement;
  root.style.colorScheme = theme.dark ? "dark" : "light";
  root.dataset.theme = theme.dark ? "dark" : "light";
  root.dataset.motion = theme.reduced_motion ? "off" : "on";
  for (const [name, value] of Object.entries(theme.tokens || {})) {
    root.style.setProperty(name, value);
  }
}

addEventListener("message", (event) => {
  if (event.source !== parent) return;
  let message;
  try {
    message = typeof event.data === "string" ? JSON.parse(event.data) : event.data;
  } catch {
    return;
  }
  if (!message || message.irori !== BRIDGE) return;
  if (message.event) {
    if (message.event === "theme") applyTheme(message.value);
    for (const listener of listeners.get(message.event) || []) {
      try {
        listener(message.value);
      } catch (error) {
        console.error(error);
      }
    }
    return;
  }
  const pending = waiting.get(message.id);
  if (!pending) return;
  waiting.delete(message.id);
  if (message.error != null) pending.reject(new Error(message.error));
  else pending.resolve(message.value === undefined ? null : message.value);
});

function since(value) {
  return value instanceof Date ? value.toISOString() : value;
}

export const irori = {
  /** Greets the shell once and applies the dashboard's theme. Every other call waits for it. */
  ready() {
    // Whether the page has a button of its own to ask for changes: if not, the shell shows one.
    greeting ??= ask("hello", { button: !!document.querySelector("body [data-irori-ask]") }).then((hello) => {
      applyTheme(hello.theme);
      return hello;
    });
    return greeting;
  },
  /** The entities this dashboard may read, their devices and areas, and their states. */
  async home() {
    await this.ready();
    return ask("home");
  },
  /** Sends a command, such as `turn_on`, to an entity this dashboard may control. */
  async command(entity_id, command, data) {
    await this.ready();
    return ask("command", { entity_id, command, data: data === undefined ? null : data });
  },
  /** The last day's states of one entity, oldest first. */
  async history(entity_id) {
    await this.ready();
    return ask("history", { entity_id });
  },
  /** Hourly summaries of one entity since a time (a Date or RFC 3339 text). */
  async summary(entity_id, from) {
    await this.ready();
    return ask("summary", { entity_id, since: since(from) });
  },
  /**
   * How much each of some counters (an energy or a water meter) went up, in every hour, day or
   * month of a period. `per` is "hour", "day" or "month". `null` means there is no record.
   */
  async totals(entity_ids, { since: from, until, per }) {
    await this.ready();
    return ask("totals", { entity_ids, since: since(from), until: since(until), per });
  },
  /** For a dashboard that comes with an extension: that extension's settings. */
  async settings() {
    await this.ready();
    return ask("settings");
  },
  /** A camera's current picture, as a data: URL for an <img>. */
  async picture(entity_id) {
    await this.ready();
    return ask("picture", { entity_id });
  },
  /** Listens for `state`, `changed` or `theme`. Answers a function that stops listening. */
  on(event, listener) {
    if (!listeners.has(event)) listeners.set(event, new Set());
    listeners.get(event).add(listener);
    return () => listeners.get(event).delete(listener);
  },
  /**
   * Opens Irori's assistant beside the dashboard, to change it. Only for those who may change
   * it: `can.ask` in `ready()` says whether this person may. Every element with the attribute
   * `data-irori-ask` does this when pressed, and is hidden from everybody else.
   */
  async ask() {
    await this.ready();
    return ask("ask");
  },
  /** Writes a line to the console of the Irori page around the dashboard. */
  log(text) {
    post({ irori: BRIDGE, id: 0, op: "log", args: String(text) });
  },
};

// A page's own console is out of sight on a wall tablet: say what broke where it can be read.
addEventListener("error", (event) => irori.log(`error: ${event.message}`));
addEventListener("unhandledrejection", (event) =>
  irori.log(`unhandled rejection: ${event.reason && event.reason.message ? event.reason.message : event.reason}`),
);

// The button that asks for changes: hidden until the shell says this person may change the
// dashboard, and then opening the assistant when pressed, wherever the page puts it.
const asking = document.createElement("style");
asking.textContent = "html:not([data-irori-can-ask]) [data-irori-ask] { display: none !important; }";
document.head.append(asking);
document.addEventListener("click", (event) => {
  // Not `<html>` itself: whether this person may ask is marked there, under another name.
  const button = event.target instanceof Element ? event.target.closest("body [data-irori-ask]") : null;
  if (!button) return;
  event.preventDefault();
  irori.ask().catch((error) => irori.log(`ask: ${error.message}`));
});

irori.ready().then((hello) => {
  if (hello && hello.can && hello.can.ask) document.documentElement.dataset.iroriCanAsk = "";
  // The greeting went before the page's own script ran, so a button it adds later, or takes
  // away, is told to the shell as it happens: the shell shows its own only when there is none.
  let told = !!document.querySelector("body [data-irori-ask]");
  const check = () => {
    const now = !!document.querySelector("body [data-irori-ask]");
    if (now === told) return;
    told = now;
    ask("button", { button: now }).catch(() => {});
  };
  new MutationObserver(check).observe(document.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["data-irori-ask"],
  });
  check();
});

export default irori;
