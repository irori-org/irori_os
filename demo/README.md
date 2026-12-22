# Try Irori

Irori's real web UI with its server faked inside the browser, so somebody can click through a
home without installing anything. It is a folder of static files: there is no server behind it.

This is a proof of the idea. The floorplan is there, every official extension that has devices has
some, and they do as they're told: lights, plugs, locks, covers, players, thermostats, water
heaters, the vacuum, settings and buttons. Cameras have no picture and firmware doesn't update.
The other pages open, and what they ask for beyond the home itself answers "This is not available
in the demo." It isn't published anywhere.

## Build and open it

```sh
cargo xtask ui      # the web UI
cargo xtask demo    # demo/dist: that UI with the fake in front of it
python3 -m http.server 8570 --bind 127.0.0.1 --directory demo/dist
```

Then open <http://127.0.0.1:8570/>. The UI's addresses start at `/`, so the folder has to be
served from the root of its address, not from a path under it. Python's server doesn't know
`404.html`, so there reloading a page such as `/devices` finds nothing; GitHub Pages does.

## What is here

| | |
|---|---|
| `fake.js` | Runs before the page and replaces `fetch` and `WebSocket`. Answers a short list of addresses under `/api/` and refuses the rest. Adds the banner |
| `snapshot.json` | What it answers from, recorded from a real Irori |
| `record.mjs` | Records it again |
| `devices/` | What each of the other extensions says about its pretend devices |
| `capture.rs` | Writes `devices/`, from a test in each extension (`src/demo.rs`) |
| `replay.mjs` | Says `devices/` to Irori in the extension's place while recording |
| `seed/` | The rooms and the floorplan of the home it is recorded from |
| `fake.test.mjs` | `node --test demo/fake.test.mjs` |

A command changes a copy of the home in the page's memory. Reloading starts over.

## Recording the snapshot

```sh
cargo build -p irori
node demo/record.mjs target/debug/irori
```

This starts a scratch home on `127.0.0.1:8569` (`DEMO_PORT` picks another port), installs the
Demo extension, adds its devices and those in `devices/`, saves what the server answers, and
deletes the home. Record it again when a test in `xtask/src/demo.rs` says the types no longer
read it.

The other extensions don't run: they would look for real devices on the network, or download
software. `replay.mjs` stands in for each, so Irori checks their devices and gives them ids as it
does for the real ones.

## The other extensions' devices

```sh
DEMO_DEVICES="$PWD/demo/devices" cargo test --workspace demo_devices -- --ignored
```

This runs each extension's own code against the fake device or service its tests use, on this
machine only, and writes down the devices, entities and values that come out. To change what an
extension has in the demo, edit its `src/demo.rs`, run this, give a new device a room in
`record.mjs`, and record the snapshot again. Names, serial numbers and addresses are made up.
