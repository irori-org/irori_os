# Try Irori

Irori's real web UI with its server faked inside the browser, so somebody can click through a
home without installing anything. It is a folder of static files: there is no server behind it.

This is a proof of the idea. The floorplan is there and its lights and plugs switch. The other
pages open, and what they ask for beyond the home itself answers "This is not available in the
demo." The floorplan itself says nothing when a click on another device is refused. It isn't
published anywhere.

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
| `snapshot.json` | What it answers from, recorded from a real Irori with the Demo extension |
| `record.mjs` | Records it again |
| `seed/` | The rooms and the floorplan of the home it is recorded from |
| `fake.test.mjs` | `node --test demo/fake.test.mjs` |

A command changes a copy of the home in the page's memory. Reloading starts over.

## Recording the snapshot

```sh
cargo build -p irori
node demo/record.mjs target/debug/irori
```

This starts a scratch home on `127.0.0.1:8569` (`DEMO_PORT` picks another port), installs the
Demo extension, adds its devices, saves what the server answers, and deletes the home. Record it
again when a test in `xtask/src/demo.rs` says the types no longer read it.
