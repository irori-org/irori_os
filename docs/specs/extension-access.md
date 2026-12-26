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
| Home Assistant app | The Supervisor [turns seccomp off](https://github.com/home-assistant/supervisor/blob/main/supervisor/docker/interface.py) and Home Assistant OS has user namespaces. What probably stops it is Docker's [default AppArmor profile](https://github.com/moby/profiles/blob/main/apparmor/template.go), which denies `mount` | Not enforced in the first version. To try later: an `apparmor.txt` of the app's own. A new `/proc` may still be refused, because Docker masks parts of it |
| macOS (development) | `sandbox-exec` works but is deprecated | Not enforced |

The mechanisms considered:

- **User, mount, PID and network namespaces: recommended.** One mechanism covers files, devices,
  processes and the network, and it is available on the main target.
- **Landlock:** needs no root, but Raspberry Pi OS does not include it. Files need kernel 5.13 and
  TCP rules 6.7, and network rules name a port, never an address
  ([manual](https://man7.org/linux/man-pages/man7/landlock.7.html)). It can be
  a later layer that limits files on Ubuntu without the AppArmor profile, and in Docker, whose default
  seccomp profile allows the Landlock calls. Both need a kernel that has it turned on.
- **seccomp:** available nearly everywhere, but a filter
  [cannot read the path or address](https://docs.kernel.org/userspace-api/seccomp_filter.html) of a
  call. It cannot enforce this list, but it can refuse whole kinds of socket (`lan`, §3).
- **systemd (`IPAddressDeny=`, `DeviceAllow=`):** the limits apply to a whole unit, so each extension
  would need a unit of its own, created with root. It does not exist in Docker.

## 3. Recommended design

Irori starts each extension through a hidden subcommand of its own binary. That launcher enters new
namespaces, builds the view below, and then runs the extension. No other program has to be installed.

| Declared | What the extension gets |
|---|---|
| Nothing | Its package (read-only), its `extension-data/<id>`, an empty `/tmp`, system libraries, certificates and time zone data (read-only). It sees only its own processes. No network. A short, fixed list of environment variables |
| `network` | Still no direct network. A proxy inside Irori connects it to the declared hosts only. The proxy resolves the name, checks the address and connects to that same address. It refuses private addresses, this machine's own addresses, and every network the machine is directly connected to: with IPv6, devices at home often have public addresses |
| `lan` | The machine's network, because discovery needs multicast and broadcast. **This also gives it the internet and the services on this machine**, so it is called "Local network and internet" everywhere, and `network` is then shown as not enforced. The machine's network also brings its abstract Unix sockets, such as a desktop's X server. Without `bluetooth`, a seccomp filter closes them: it refuses `socket(AF_UNIX)`, `io_uring_setup` and calls from other (32-bit) architectures |
| `serial` | Those device files only |
| `bluetooth` | The system D-Bus socket. This reaches other system services too. One of them, systemd-resolved, looks up internet names, which is enough to send data out, so `network` is shown as not enforced here as well. Later, a filter can pass only messages to and from `org.bluez` |
| `host_fs` | Those paths only. **Every path counts as full access except a short list of folders.** `full_access()` accepts anything under `$CONFIG` or `$DATA` today, which includes `secrets.toml`, `users.toml` and other extensions' programs. The list starts with one entry, `$CONFIG/flows`, and only together with `services:call`: writing an automation is a way to call services |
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
- That launcher must not become the way out: through `/proc/<launcher>/root` an extension could reach
  every file. Once set up, the launcher makes itself unreadable (`PR_SET_DUMPABLE` 0). Before the
  extension runs, the launcher drops all capabilities, sets `no_new_privs` and closes inherited
  files. The extension ends when the launcher is killed.
- Irori sets `PR_SET_DUMPABLE` to 0 on itself too, so another process of the same user cannot read its
  environment or memory. This works on every Linux system, Docker included.
- The fixed list of environment variables keeps `PATH`, `HOME`, locale and time zone. An extension that
  is not isolated also gets the home's proxy and certificate variables (`HTTPS_PROXY`, `NO_PROXY`,
  `NODE_EXTRA_CA_CERTS` and the like), which downloads need. Irori's proxy connects through the home's
  proxy where there is one. If that proxy resolves names itself, Irori's address check is incomplete.
- Extensions that connect to Irori themselves are not started by it, so they cannot be isolated.
- At startup Irori tries the **whole** setup once, up to a running program, and records the result. On
  Ubuntu the namespace itself can be created and only the next steps fail. Irori never guesses from
  the name of the system.

**When isolation fails.** An extension that was isolated before is never started without isolation
unless the owner approves that. It stays stopped, with the reason on its card. This covers a home
restored into Docker, a changed kernel setting, and a single failed start. An approval records whether
it was given with or without isolation.

**Extensions that are already installed.** After the update they start isolated where that works, and
the card names each host that the proxy refused, because some will have declared too little. Irori
cannot see a refused file or a direct connection; those show only in the extension's own error, which
the card already carries. Where isolation does not work, they keep running with the warning below, and their next update asks for approval.

**Where it is not enforced,** Irori says so on the extension's card, before an install, and in the
CLI: "This system cannot limit extensions. This extension can do anything Irori can do." For `lan`:
"Local network and internet, including this machine's services." The clean environment applies there
too, and the Home Assistant app's `entrypoint.sh` removes
`SUPERVISOR_TOKEN`, which Irori does not use yet. Without isolation `secrets.toml` stays readable, so
the warning is still needed.

## 4. Official extensions

| Extension | Needs | Effect |
|---|---|---|
| demo | Nothing | None |
| automations | `$CONFIG/flows`, read and write | The folder must be created before the start |
| met_no, forecast_solar, petkit | Declared hosts | Through the proxy |
| switchbot | Declared host, D-Bus | Through the proxy, plus the D-Bus socket, so its hosts are shown as not enforced |
| airgradient, bambu, cast, echonet, esphome, homeassistant, mqtt, onvif, tplink, tuya | Local network | Files and processes are isolated, the network is not |
| ical | Local network, and any server the owner enters | Works because `lan` keeps the network. The host list alone would break it |
| zigbee, matter, cloudflared | `host_shell` | Not isolated. They get the fixed environment, with what `curl`, Node.js and `pnpm` need |

Each one is run isolated against its stand-in, and on a real Raspberry Pi, before this ships. One that
fails is fixed, not started without isolation.

## 5. Steps

1. **The smallest useful step, and the pull request to build next:** the launcher with file, process
   and environment isolation, the `network` proxy, the `lan` socket filter, the rules for failed
   isolation, the narrower `host_fs`, and the honest wording. File isolation has to come
   first: without it, an extension could change one that has full access, and any network limit could
   be avoided. It also corrects [protocols.md](protocols.md) §3, which says the operating system
   already enforces this.
2. **Later:** the AppArmor profiles for Ubuntu and the Home Assistant app, Landlock for files on Ubuntu
   and in Docker, the D-Bus filter, and a way to keep `lan` extensions off the internet.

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

The reviewer of this plan reproduced three more ways out and their fixes with small stand-ins: abstract
sockets with the machine's network, `/proc/<launcher>/root`, and Irori's own environment.

**Not tested:** the loopback forwarder with an ordinary HTTP client (the test program spoke to the
proxy's Unix socket directly), a real Raspberry Pi, Docker, Home Assistant OS, serial and Bluetooth devices, and any
official extension under isolation. Those rows come from kernel settings and documentation. The Pi is
the first thing to check when this is built.

## 7. Decisions for the owner

1. **Where isolation is not available, may an extension from another author be installed?** In the
   first version that is Docker, the Home Assistant app, Ubuntu and macOS. Recommended: yes, but only after
   the approval that full access already needs, for each extension. Irori asks again if isolation is
   lost later.
2. **May `lan` include the internet in the first version?** Recommended: yes, called "Local network and
   internet" everywhere, including before an install.
   Blocking it needs root or much more work.
3. **Are official extensions isolated too?** Recommended: yes, except those with `host_shell`. The
   same rules then apply to everyone, and problems are found early.
