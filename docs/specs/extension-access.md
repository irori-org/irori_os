# Plan: enforce the access an extension declares

Status: **proposed**. Nothing here is built yet. It covers the enforcement half of ROADMAP C26;
package signing is separate. The permissions themselves are in [extensions.md](extensions.md) §7.

## 1. The problem

Irori starts an extension as its own user and passes on its whole environment (`spawn` in
`crates/irori-protocol/src/process.rs`). Whatever its manifest says, an extension can read
`secrets.toml`, replace the program of another extension, signal Irori, and connect to any address.
Only `api` scopes and `expose` are enforced today.

## 2. What each system allows

| System | Isolation without root | Result |
|---|---|---|
| Raspberry Pi OS, Debian: systemd service or started by a user | User namespaces. The Pi kernels include them, but not Landlock ([request open](https://github.com/raspberrypi/linux/issues/7801)) | Enforced |
| Ubuntu 24.04 and later | User namespaces are [restricted by AppArmor](https://documentation.ubuntu.com/release-notes/24.04/) unless the program has a profile | Not enforced in the first version. Later, `install.sh --system` can add a profile, which needs root once |
| Docker image | Docker's [default seccomp profile](https://github.com/moby/profiles/blob/main/seccomp/default.json) refuses new namespaces without `CAP_SYS_ADMIN` | Not enforced |
| Home Assistant app | As Docker. Home Assistant OS's [kernel settings](https://github.com/home-assistant/operating-system/tree/dev/buildroot-external/kernel) enable AppArmor and do not mention Landlock | Not enforced |
| macOS (development) | `sandbox-exec` works but is deprecated | Not enforced |

The mechanisms considered:

- **User, mount, PID and network namespaces: recommended.** One mechanism covers files, devices,
  processes and the network, and it is available on the main target.
- **Landlock:** needs no root, but Raspberry Pi OS does not include it. Files need kernel 5.13 and
  TCP rules 6.7, and network rules name a port, never an address
  ([manual](https://man7.org/linux/man-pages/man7/landlock.7.html)). It can be a later layer, mainly
  for Docker on hosts that have it.
- **seccomp:** available nearly everywhere, but a filter
  [cannot read the path or address](https://docs.kernel.org/userspace-api/seccomp_filter.html) of a
  call. Useful later to reduce the kernel's exposure, not to enforce this list.
- **systemd (`IPAddressDeny=`, `DeviceAllow=`):** the limits apply to a whole unit, so each extension
  would need a unit of its own, created with root. It does not exist in Docker.

## 3. Recommended design

Irori starts each extension through a hidden subcommand of its own binary. That launcher enters new
namespaces, builds the view below, and then runs the extension. No other program has to be installed.

| Declared | What the extension gets |
|---|---|
| Nothing | Its package (read-only), its `extension-data/<id>`, an empty `/tmp`, system libraries, certificates and time zone data (read-only). It sees only its own processes. No network. A short, fixed list of environment variables |
| `network` | Still no direct network. A proxy inside Irori connects it to the declared hosts only. The proxy resolves the name, refuses private addresses, and connects to the address it checked |
| `lan` | The machine's network, because discovery needs multicast and broadcast. **This also gives it the internet and the services on this machine**, so `network` is then shown but not enforced |
| `serial` | Those device files only |
| `bluetooth` | The system D-Bus socket. This reaches other system services too, within what D-Bus allows Irori's user |
| `host_fs` | Those paths only. `$CONFIG` or `$DATA` as a whole contains secrets and other extensions' programs, so it has to count as full access |
| `host_shell` | Not isolated. It already means full access |

Details that the build must handle:

- `HTTPS_PROXY` needs a TCP address, and the extension's network is empty. So the launcher keeps
  running beside the extension, listens on a loopback port inside that network, and forwards to
  Irori's proxy over a Unix socket. The HTTP client that official extensions use already reads the
  variable; an extension in another language must support it. Only TCP passes.
- The tests' stand-ins listen on `127.0.0.1` and are chosen with `IRORI_*` variables, which this
  design blocks. Debug builds need an explicit exception for tests.
- The workspace forbids `unsafe`, and the call that enters a namespace is `unsafe` in `rustix`. It
  goes in one very small crate of its own.
- Extensions that connect to Irori themselves are not started by it, so they cannot be isolated.
- At startup Irori tries the isolation once and records the result. It never guesses from the
  name of the system.

**Where it is not enforced,** Irori says so on the extension's card, before an install, and in the
CLI: "This system cannot limit extensions. This extension can do anything Irori can do." For `lan`:
"Can reach your local network, this machine's services and the internet." The clean environment
applies everywhere, but without isolation it only prevents accidental inheritance: an extension can
still read Irori's own environment through `/proc`, including Home Assistant's token in its app.

## 4. Official extensions

| Extension | Needs | Effect |
|---|---|---|
| demo | Nothing | None |
| automations | `$CONFIG/flows`, read and write | The folder must be created before the start |
| met_no, forecast_solar, petkit | Declared hosts | Through the proxy |
| switchbot | Declared host, D-Bus | Through the proxy, plus the D-Bus socket |
| airgradient, bambu, cast, echonet, esphome, homeassistant, mqtt, onvif, tplink, tuya | Local network | Files and processes are isolated, the network is not |
| ical | Local network, and any server the owner enters | Works because `lan` keeps the network. The host list alone would break it |
| zigbee, matter, cloudflared | `host_shell` | Not isolated. They get the fixed environment, which must keep what `curl`, Node.js and `pnpm` need (`PATH`, `HOME`) |

Each one is run isolated against its stand-in device or service before this ships.

## 5. Steps

1. **The smallest useful step, and the pull request to build next:** the launcher with file, process
   and environment isolation, the `network` proxy, and the honest wording. File isolation has to come
   first: without it, an extension could change one that has full access, and any network limit could
   be avoided. It also corrects [protocols.md](protocols.md) §3, which says the operating system
   already enforces this.
2. **Later:** the AppArmor profile for Ubuntu, Landlock for Docker where the host has it, and a way
   to keep `lan` extensions off the internet.

## 6. What was tested

On 2026-12-25, on GitHub's Ubuntu 24.04 (ARM) and 26.04 (Intel/AMD) machines, with `bubblewrap` in
place of the launcher, a small test proxy, and the options of `install/irori.service`, without root:

| Attempt | No isolation (today) | `network` | `lan` |
|---|---|---|---|
| Read `secrets.toml`, also through `/proc` | Works | Refused | Refused |
| Change another extension's program | Works | Refused | Refused |
| Signal Irori's process | Works | Refused | Refused |
| Connect to the system D-Bus | Works | Refused | Refused |
| Connect directly to the internet, or to `127.0.0.1:8480` | Works | Refused | Works |
| Declared host through the proxy | Works | Works | Works |
| Other host, or a declared name with a private address, through the proxy | Refused | Refused | Refused |

This was with Ubuntu's restriction turned off. With it on, as Ubuntu ships, the isolated program did
not start.

**Not tested:** the loopback forwarder with an ordinary HTTP client (the test program spoke to the
proxy's Unix socket directly), a real Raspberry Pi, Docker, Home Assistant OS, serial and Bluetooth devices, and any
official extension under isolation. Those rows come from kernel settings and documentation. The Pi is
the first thing to check when this is built.

## 7. Decisions for the owner

1. **Where isolation is not available, may an extension from another author be installed?** In the
   first version that is Docker, the Home Assistant app, Ubuntu and macOS. Recommended: yes, but only after the approval that full access already needs.
2. **May `lan` include the internet in the first version, stated on the page?** Recommended: yes.
   Blocking it needs root or much more work.
3. **Are official extensions isolated too?** Recommended: yes, except those with `host_shell`. The
   same rules then apply to everyone, and problems are found early.
