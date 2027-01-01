# irori-protocol-eufy

Eufy Security cameras through Eufy's cloud: motion and person events, battery, guard mode, and
live video that stops by itself. Written for the SoloCam S220 (T8134) and the Solar Wall Light Cam
S120 (T81A0), which run on a battery. Other Eufy cameras appear too, with what the library reports
that they can do.

Eufy publishes no API. The extension runs the community library
[`eufy-sdk`](https://www.npmjs.com/package/@mega-yfue/eufy-sdk) 0.7.0 (Apache-2.0), which
communicates with Eufy the way the Eufy app does. Eufy can change this without notice.

`eufy-security-ws`, which Home Assistant's Eufy integration uses, was archived in September 2026.
`eufy-sdk` is its successor and is maintained.

## How it works

Three parts:

- **The library** runs on Node.js. The extension downloads both, through `irori-node-runtime`, only
  after an account is entered. The version of the library is fixed: a new version comes with a new
  version of this extension. [`npm/pnpm-lock.yaml`](npm) names every package it needs, with its
  version and checksum, so every home gets the same ones. A package that does not match its
  checksum is refused. See
  [Changing a locked version](../../../CONTRIBUTING.md#changing-a-locked-version).
- **[`bridge/bridge.mjs`](bridge/bridge.mjs)** loads the library and passes on only what Irori uses.
  It exits when its connection to the extension closes, so a camera does not keep sending because
  the extension stopped.
- **The extension** (Rust) decides when to sign in, which entities a camera has, and how long live
  video may run.

## Entities

| Entity | What |
|---|---|
| Camera | Live video, and the picture of the last event |
| Motion | On for 30 seconds after an event. A person, a pet or a vehicle is also motion |
| Person | On for 30 seconds after a person is seen, known or not |
| Pet, Vehicle, Sound | The same, only if the camera can detect them |
| Doorbell | An event for each press, on a doorbell |
| Guard mode | `away`, `home`, `schedule`, `custom1` to `custom3`, `off`, `geofence`, `disarmed` |
| Battery, Charging, Battery temperature, Wi-Fi signal | Diagnostics, if the camera reports them |

Motion and person events depend on the camera's own settings and guard mode: in a mode that does
not detect, Eufy sends no events. An event that is more than two minutes old when it arrives is
ignored.

## The battery

- **Nothing is read on a timer.** The extension wakes a camera for the first listing after a start,
  for live video, and to change its guard mode.
- **Live video always stops.** The limit is 2 minutes, and can be set from 1 to 10. It belongs to
  the camera: a second page that starts to watch does not extend it. Video also stops about 10
  seconds after the last page that shows it closes. The script and the library each have a limit of
  their own, in case the extension fails.
- **The camera's page and panel start live video when they open**, and can start it again when a
  hidden browser tab becomes visible. Close them when you do not need them.
- **The picture does not wake the camera.** It is the one that came with the last event. Before
  the first event, there is no picture.
- A camera that is asleep can take more than 10 seconds to start. The page stops waiting after 15
  seconds, but the camera continues to start: select Try again.

A camera that does not answer when Irori lists the account stays in the home. Irori reads it again
after 5 minutes, then less and less often, up to once every 6 hours. A camera is removed only when
the account no longer has it. When Eufy gives only a part of the list, Irori removes nothing, and
asks for the list again after 5 minutes, then less often.

## Guard mode

Each camera has its own guard mode, and changing it changes only that camera. In the Eufy app, the
mode of a home applies to all its cameras.

Irori shows a new mode after the camera confirms it. If the camera does not answer, Irori says that
the mode may or may not have changed, and does not send it again. Irori waits 10 seconds for a
service call, so an automation can report a failure when the camera was asleep and confirmed the
mode later. The entity then shows the mode that the camera confirmed.

An account that the cameras are shared with must be an administrator to change the mode. For a
guest, Irori refuses the change before it sends anything.

## Settings

```toml
[eufy]
email = "…"
# A secret: kept in secrets.toml and never shown again.
password = "…"
# The country selected when the account was created. It selects the Eufy server.
country = "JP"
# Live video stops after this many minutes (1 to 10).
live_minutes = 2
```

Enter the email address, password and country together, or none of them. Without an account the
extension downloads nothing and contacts nobody.

## Sharing the account

**Signing in may sign out the Eufy app or Home Assistant** if they use the same account. The
library's documents do not agree on whether it does. To avoid this, create a second Eufy account,
share the cameras with it in the Eufy app, and enter that account in Irori.

- Eufy may send a **verification code** at the first sign-in. The extension's health says so. Open
  **+ Add device**, select Eufy Security, and enter the code. After a restart, Irori does not
  request another code by itself.
- The session is stored in the extension's data directory, so a restart does not sign in again. The
  files there are enough to use the account until the session expires.
- Irori signs in at most 6 times a day, and by itself at most once every 15 minutes. Failed
  sign-ins count. The library cannot sign in again without Irori: only the client that signs in has
  the password, and a client without it replaces it afterwards.
- A refused password is not tried again while the extension runs.
- If Eufy ends the session soon after a sign-in, another program probably uses the same account.
  Irori then waits at least an hour before it signs in again.

## Tests

The tests use a stand-in for the library ([`bridge/fake-sdk`](bridge/fake-sdk)), which contacts
nobody:

```sh
cargo test -p irori-protocol-eufy
node --test extensions/protocols/eufy/bridge/bridge.test.mjs
```

## Not yet

- **Not tried with a real account or a real camera.** All of this was built against the stand-in.
  The real library was only loaded, with no internet access, to check that it has everything the
  script uses.
- Live video of the Solar Wall Light Cam S120: the library has an open report that it does not
  start ([ha-eufy-sdk-bridge#223](https://github.com/mega-yfue/ha-eufy-sdk-bridge/issues/223)).
- Sound in live video, talking through the camera, and a choice of video quality.
- The light of the Solar Wall Light Cam S120, and other camera settings.
- A CAPTCHA. If Eufy asks for one, Irori says so. Wait a few hours and sign in again.
- Recorded clips.
