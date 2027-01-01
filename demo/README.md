# Try Irori

Irori's real web UI with its server faked inside the browser, so somebody can click through a
home without installing anything. It is a folder of static files: there is no server behind it.

It is published at <https://try.irori-os.com>. The first address, <https://try.irori-org.workers.dev>,
still works. The pages are Irori's own, unchanged: whatever is different comes from the server not
being there. The floorplan, every official extension that has devices, the network map, automations,
dashboards, helpers, a shopping list, rooms, the activity log and the import of Home Assistant's
statistics are there, and the devices do as they're told. The weather, the solar forecast and the
calendars follow the visitor's own clock, and nothing is asked of a weather or calendar service.
The terminal and the Claude account are refused, and stay so. Cameras have a picture on the
dashboard only, and firmware doesn't update. What else a page asks for answers "This is not
available in the demo."

## Build and open it

```sh
cargo xtask ui      # the web UI
cargo xtask demo    # demo/dist: that UI with the fake in front of it
node demo/serve.mjs
```

The build needs two targets of the compiler:
`rustup target add wasm32-unknown-unknown wasm32-wasip1`.

Then open <http://127.0.0.1:8570/>. The UI's addresses start at `/`, so the folder has to be served
from the root of its address, not from a path under it. A host has to do two things more,
as `serve.mjs` does: answer the page (`index.html`, or its copy `404.html`) for an address with no
file, so a page such as `/devices` can be reloaded, and send `Access-Control-Allow-Origin: *`,
without which the dashboard and the Automations page stay empty.

## What is here

| | |
|---|---|
| `history.js` | Makes up a past for every device: a day of changes, and hourly values for up to a year. Worked out from the time and the entity's id, never recorded |
| `fake.js` | Runs before the page and replaces `fetch` and `WebSocket`. Answers a short list of addresses under `/api/` and refuses the rest. Adds the banner |
| `boards.js` | Dashboards: made, changed, saved, and put together into a page the browser frames |
| `helpers.js` | Helpers: made, worked out again when what they read changes, and commanded |
| `rules/` | Irori's own Rust code for helpers, the floorplan and the assistant's guide, compiled for the browser. Loaded when first needed |
| `automations/` | The Automations extension's own engine, compiled for the browser |
| `engine.js` | Runs that engine: gives it files, a clock and chance, and answers it as Irori's core does |
| `home_assistant.js` | The automations of a pretend Home Assistant, to bring over |
| `chat.js` | The assistant: what it is told, and what it does with the answer |
| `assistant/` | The relay to a model that `chat.js` asks, with its limits |
| `snapshot.json` | What it answers from, recorded from a real Irori |
| `record.mjs` | Records it again |
| `serve.mjs` | Serves the build on this machine |
| `devices/` | What each of the other extensions says about its pretend devices |
| `capture.rs` | Writes `devices/`, from a test in each extension (`src/demo.rs`) |
| `replay.mjs` | Says `devices/` to Irori in the extension's place while recording |
| `seed/` | The rooms, the floorplan, the location and the automations of the home it is recorded from |
| `fake.test.mjs` | `node --test demo/fake.test.mjs demo/assistant/worker.test.mjs`, after `cargo xtask demo` |

A command changes a copy of the home in the page's memory. Reloading starts over.

## Automations

The page is the extension's own, and so is the engine behind it: the same Rust code that runs in an
installed Irori, compiled as WASI. `engine.js` starts it a second after the page, or when it is first
asked, and exchanges with it the lines of JSON that the core does. Flows really run: they wait, act on
the home's devices, and keep runs, versions and tests. All of that is in the page's memory, and a
reload starts over. A flow runs only while the page is open.

The sample automations are in `seed/flows`. Recording stops when one of them has a problem.

## The assistant

The demo has an assistant only when it is built with the address of a relay:

```sh
node demo/assistant/stand_in.mjs                                  # a pretend one, on this machine
DEMO_ASSISTANT_URL=http://127.0.0.1:8571/ cargo xtask demo
```

Without one it says what Irori says when nobody has set it up. With one it does in each chat what
Irori's does: answers questions about the home and its devices, writes and changes dashboards and
automations, fills in the helper builder, and draws on the floorplan. When the model leaves out an
automation's description, its mode or that other flows can run it, `chat.js` keeps the saved one.

A static page can't keep a key, so `assistant/worker.mjs` stands between it and the model: a
Cloudflare Worker that asks a model on Workers AI. Irori gives
a model tools to call. Here the model writes what it wants done as blocks in its answer, which
`chat.js` takes out, checks with Irori's rules and carries out. When something is wrong with them,
the model is told what and tries again, up to twice.

A question leaves the browser, with the state of the made-up home and the last few messages. Settings
says so, in the words Irori has for a model in the cloud. The relay keeps no question and no answer.
It counts visitors under a salted hash of their address, and deletes the counts when a new day's
first question comes. The model can't read pictures, so an attached floorplan gets an error.

`assistant/wrangler.jsonc` has the settings: the model, what other sites may ask, and the questions a
day for one visitor (10) and for everybody (200). A question about a dashboard counts as four, and
so does each try after the first. A visitor who asks more
than 10 times a minute is refused for a while. Cloudflare counts that loosely, and in a trial let
about 60 quick requests through first: it slows a flood, and the counts above are the real limit.

Cloudflare has no spending limit for Workers AI, so the relay keeps one: the answers of a day may
cost `DAY_NEURONS` (9,000). Before it asks the model it takes off the most the answer could cost, and
afterwards gives back what wasn't used, so many questions at once can't pass the limit either. When
a visitor stops an answer, the relay reads it to its end to learn what it cost; if Cloudflare ends
the Worker first, the whole amount stays taken off. A question the model never got costs nothing and
doesn't count. The
first 10,000 Neurons a day are free on the free plan and the paid one. Another model needs its own
prices in `NEURONS_IN` and `NEURONS_OUT`. A `DAY_LIMIT` of 0 turns the assistant off.

When there is no answer, the chat shows why.

## Publishing it

One Cloudflare Worker, named `try`, has the demo's files and the relay, which is at `/demo/ask` on
the same address. `assistant/wrangler.jsonc` names the addresses: publishing makes the DNS record and
the certificate for `try.irori-os.com`, whose domain is in the same account. Nothing publishes it on its own: after a change, somebody with the Cloudflare
account runs

```sh
export RUSTFLAGS="--remap-path-prefix=$HOME=/build"
cargo xtask ui
DEMO_ASSISTANT_URL=/demo/ask cargo xtask demo
cd demo/assistant && npx wrangler deploy
```

`cf` can publish it too. It needs its own settings files, so do it from a copy of `demo/` outside the
checkout: in the copy's `assistant/`, a `package.json` with `{"private": true, "type": "module"}`, `npm i -D cf wrangler` and `cf migrate`, then
`cf deploy --dry-run` to see that the settings are the same, and `cf deploy`.

Without the first line, the compiled files have the paths of the folders they were built in, and so
the name of whoever built them. For the first minute at a new address, some requests get an error.

Requests for files are free and have no limit. Only what the Worker answers itself counts towards
the free plan's 100,000 requests a day.

## Recording the snapshot

```sh
cargo xtask ui
cargo build -p irori
node demo/record.mjs target/debug/irori
```

This starts a scratch home on `127.0.0.1:8569` (`DEMO_PORT` picks another port), installs the
Demo and Automations extensions, adds the Demo's devices and those in `devices/`, saves what the server answers, and
deletes the home. Record it again when a test in `xtask/src/demo.rs` says the types no longer
read it.

The extensions of `devices/` don't run: they would look for real devices on the network, or download
software. `replay.mjs` stands in for each, so Irori checks their devices and gives them ids as it
does for the real ones.

## The other extensions' devices

```sh
DEMO_DEVICES="$PWD/demo/devices" cargo test --workspace demo_devices -- --ignored
```

This runs each extension's own code against the fake device or service its tests use, on this
machine only, and writes down the devices, entities and values that come out. To change what an
extension has in the demo, edit its `src/demo.rs`, run this, give a new device a room in
`record.mjs` (or `null` for none), and record the snapshot again. Names, serial numbers and addresses are made up.
