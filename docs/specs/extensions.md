# Spec: extension manifest

Status: **accepted for Phase 0** (M0.6, part A). Changes go through a PR that updates this file,
the types in `crates/irori-types`, the generated `schemas/`, and the examples in
`fixtures/types/` together; CI fails if the last three disagree.

The runtime contract for protocol extensions is in [protocols.md](protocols.md) (part B).

---

## 1. Purpose

Everything beyond the core is an **extension** (ROADMAP D21): the ESPHome extension, a future
SwitchBot connector, a dashboard, a terminal app. An extension is one package with a manifest
that says:

- **who it is:** id, name, version, and which versions of Irori it works with;
- **what it contributes:** a protocol, an automation engine, an app page; dashboards and cards
  later (D22);
- **what it may access:** the local network, internet hosts, serial ports, files, a shell (D23).

An extension from another author lives in its own repository. `templates/extension` is a complete
one to copy: its README lists what to change, and how to release it.

Official first-party extensions live in this repo under `extensions/` and are **not** linked
into the `irori` binary. Each is a folder with a program in it. Tests may still start the same
crate in-process through the `Protocol` trait. From the UI they look the same.

## 2. The model at a glance

```mermaid
flowchart LR
    manifest["irori-extension.toml"] --> info["[extension]<br/>id · name · version · irori"]
    manifest --> contributes["[contributes]"]
    manifest --> permissions["[permissions]<br/>lan · bluetooth · network · serial · host_fs · host_shell · expose · api"]
    contributes --> protocol["protocol"]
    contributes --> automation["automation"]
    contributes --> app["app"]
    contributes -.-> dashboard["dashboard · card<br/>(reserved)"]
```

## 3. The package

```
esphome/
  irori-extension.toml     the manifest (required)
  config.schema.json       JSON Schema for its settings (optional, external extensions)
  bin/esphome              the program (external extensions)
```

The manifest is TOML because people write it by hand. Irori reads it into the JSON data model
and checks it with the same types and JSON Schema (`schemas/extension-manifest.schema.json`)
as everything else, so editors and LLM tooling can validate it too.

Install (the Extensions page, or `POST /api/extensions/<id>/install`) copies a package into
`$DATA/extensions/<id>/` and starts it. A released Irori fetches the newest published version that
fits it (see "Releases" below). When that is the version it shipped with, and always for a
development build, official packages come from, in order: packages shipped
beside the binary (`IRORI_OFFICIAL_PACKAGES` or `/usr/share/irori/extensions`), a git checkout of
this repo (`cargo build`, only when this isn't the binary the release workflow built, and cargo
is on its PATH), or a GitHub release of this repo — a distributed release always takes this last
path, the same as a machine with no checkout at all. Uninstall stops the process, removes its
devices, and deletes the package. Update (the same request with `"update": true`, offered on
the page when the version Install would fetch is newer than the installed one, or is any other
version and the installed one cannot start) stops the process, replaces the
package and starts it again: its devices, settings and `extension-data` are untouched, and what
the old package had that the new one doesn't (what it downloaded for itself) is carried over.
Updating Irori doesn't update installed extensions. An update to an older version is refused
unless the installed one cannot start. `"version"` in the request is the version the person was
shown: when another one is on offer by then, or a newer one is found that has full access, makes
Irori reachable from the internet (`expose`) or connects to more internet hosts, the answer is 409 and nothing is installed. A third-party tarball URL uses the same machinery
(`POST /api/extensions/install`); §3.1 is how a person finds one.

**By address, a person sees the package before it is installed.** `POST /api/extensions/inspect`
with `{"url": …}` downloads the package and answers with what its manifest says: `id`,
`name`, `version`, `description`, `author`, `license`, `source`, `full_access`, `permissions` (the
manifest's own table), `webhook` and the package's `sha256`. When its `id` is an official extension's,
`official_name` is that extension's name, and `install-url` says that Irori cannot confirm that the
package is that extension. Fields the manifest doesn't give are left out. Irori keeps
the last package it showed for 15 minutes, and an install request with that address and `sha256`
installs that copy, so what is installed is what was shown, also from an address that builds its
archive for each request. A request refused only because it lacks the approval leaves the copy for
the next one. Without the copy the package is downloaded again, and refused with 409 if
its `sha256` is another one. `irori extensions install-url` does both and asks in between
([cli.md](cli.md)); the Extensions page has no install by address yet. What was installed this way
is in the catalog (`GET /api/catalog`) with `"official": false`, and on the page, marked "not
official". One whose manifest can't be read is there too, under its id and with the reason, so it can
be uninstalled.

A package can call itself by an official extension's id. The catalog and the page then show the
installed package's own name, author and access, not the official one's, and the page marks it "not
confirmed official": an Irori from before 1.5.0 didn't record where a package came from, so it may be
the official one after all. `version` and `replacement` (`name`, `author`, `license`, `source`,
`full_access`, `expose`) are what Update installs in its place, whatever version the installed package
says it is. That update carries nothing over from the old
package's folder, so nothing it left there is run by the official one; devices, settings and
`extension-data` stay.

An official extension's version is its own, not Irori's: the one in its manifest, which the
catalog (`extensions/official.toml`) repeats so the page knows it before anything is installed. A
test fails when the two differ. Raise it in both files when the extension's package changes, or
an installed copy is never offered the change.

**Releases.** An extension's packages (`<bin>-<target>.tar.gz`) are published in two ways. Each
release of Irori (`v1.10.0`) carries every official extension at the version its catalog names. One
extension is released without Irori by a tag of its own, `ext-<id>-v<version>`
(`ext-tplink-v0.3.1`), whose release holds that extension's packages only.

Each of these releases also carries `extensions.json`, which lists the versions in it: id,
version, the manifest's `irori` requirement, whether it has full access, whether it makes Irori
reachable from the internet (`expose`), its internet hosts, and
each package's file name and SHA-256. The release workflows merge those files into one index,
`index.json` on the release `extension-index`. A version is listed once, from the release that
published it first. Pre-releases, of Irori or of an extension, are published but not listed.

A released Irori reads the index when it looks for a newer version of itself
([config.md](config.md), `[updates] check`), and before an install or an update when it has not
read it in the last hour. It keeps the last copy in `$DATA/extension-index.json`. The newest version listed whose `irori` requirement the running
Irori meets, and which has a package for this machine, is the one the Extensions page and the
extension's update entity offer, if it is newer than the one this Irori shipped. The package must
match its listed SHA-256 before it is unpacked. If it can't be downloaded, an update fails and
leaves the installed version as it is, and a first install uses the version this Irori shipped.

To release one extension:

1. Raise its version in `irori-extension.toml` and `extensions/official.toml`, and check that its
   `irori` requirement names the oldest Irori it runs on. An extension that uses something no
   released Irori has yet must require the next release, and is not offered until then.
2. Merge that to `main`, tag the commit `ext-<id>-v<version>` and push the tag. The
   `Release an extension` workflow refuses a tag that disagrees with those files, a version
   already published, or a commit that is not on `main`. That check catches a mistake only: a
   tagged commit brings its own copy of the workflow. Only a tag rule in the repository's
   settings can limit who may create `ext-*` tags, so add one before the first release.

A published version's files are never replaced: running a release workflow again leaves them as
they are.

To withdraw a version, add it to `extensions/withdrawn.toml` on `main` and run the
`Extension index` workflow by hand. Deleting its release is not enough, because a release of Irori
can carry the same version. A home that has it installed keeps it, and an Irori that shipped it
still installs it: release a newer version for those.

One extension is installed, updated or uninstalled by one request at a time, and the work
finishes even if the page that asked is closed. While it's underway the catalog
(`GET /api/catalog`) gives that extension `"busy": "installing"`, `"updating"` or
`"uninstalling"`, so every page shows it. A second Install, Update or Uninstall is refused with
409, "`<id>` is already installing", and `"underway": "installing"` beside the error, which is
how a page tells that refusal from any other and follows the work instead of showing an error.
A third-party URL is claimed only once its package is downloaded and its id is known, so it isn't
shown as busy while downloading. A download that stalls (under 1 kB/s for a minute) fails rather
than holding the claim; a build from a checkout has no time limit. A package is fetched into
`$DATA/extensions/download-<n>/`, made when the fetch starts so two never share one. If Irori
stops in the middle, the next start deletes that folder. An update that had moved the old package
aside (`download-<n>.old`) without putting the new one in its place puts the old one back; one
that had, but hadn't finished carrying over what the old package fetched for itself, finishes
that before deleting the old one. An old package that can't be read is left where it is, with a
warning: it may be the only copy. Uninstalling an extension also deletes any old package of its that
an update kept, so a restart can't put it back.

How packages are signed is still Phase 3 (ROADMAP §8.1).

### 3.1 The list of extensions from other authors

`extensions/community.toml` in this repository is a list of extensions that are not official. An
entry is added by a pull request and reviewed (CONTRIBUTING.md says what is checked). The Extensions
page shows the list in a section of its own, "From other authors", and each card names the author.

A released Irori reads the list from the `main` branch, with the look for a newer version of itself
([config.md](config.md), `[updates] check`), and before an install or an update of a listed extension
when it has not read it in the last five minutes. So an entry can be added, or taken off, without a
release of Irori. An install does not go ahead when the current list can't be read, no longer has the
extension, or says something else than the person was shown: another version than `"version"` in the
request, or more access than its `"permissions"` and `"without_sign_in"` (the tables that were shown).
Irori keeps the last copy in `$DATA/community-list.toml`. Until there is one, or when Irori itself was
built after it was read, the list in the binary is shown. A development build uses its own list only.
Taking an entry off does not uninstall the extension from a home that has it.

Every released Irori reads the same file. It starts with `format = 1`; a file without that is not
taken for the list, and a layout that these releases can't read needs a file of its own.

**The review is the protection.** Irori does not limit an extension to the access it declares (§7), so
each version is reviewed, code included, before it is listed. While the list is
empty, and no extension from another author is installed, the section is not shown.

| Field | Type | Required | Notes |
|---|---|---|---|
| `id`, `name`, `version`, `irori` | as in §5 | yes | The same as in its manifest. The id can't be an official extension's, one of Irori's own (`helpers`, `irori`, `assistant`, `backup`, `users`) or another entry's |
| `author`, `license`, `source` | as in §5 | yes | |
| `releases` | as `source` | yes | The page that lists its releases |
| `category` | text | yes | `protocol`, `automation`, … |
| `description` | as in §5 | yes | |
| `permissions` | table | yes | The whole `[permissions]` of its manifest (§7); an empty table for one that asks for nothing |
| `without_sign_in` | table | no | What its manifest opens to people who have not signed in: `webhook` and `public_file`, as in §6. Left out for an extension that has neither |
| `package` | `https://` address | yes | The package. `{version}` and `{target}` (a Rust target, such as `aarch64-unknown-linux-musl`) are filled in |
| `packages.<target>` | `sha256`, `size` | yes | One table for each target there is a package for. `size` is in bytes |

An entry is for one version, so a new version is a new pull request. What is installed is what was
reviewed. A package whose SHA-256 or size differs is refused before it is unpacked, and a larger one
is not downloaded to its end. One whose manifest has another id or version, or asks for any
permission that the entry does not name, or has a `webhook` or `public_file` that is not in its
`without_sign_in`, is refused even if full access was approved. An entry whose
`irori` requirement does not match, or that has no package for this machine, is shown with the
reason and cannot be installed. A field that this Irori does not know is ignored, except inside
`permissions` and `without_sign_in`, where it makes the entry unusable: Irori could not tell a person
about it. An entry
that can't be read is left out without hiding the others.

An install from the list leaves a mark in the package (`.irori-listed`), as an official install
does, and an archive cannot bring that mark. An installed package without it that has a listed id is
not the listed extension, whatever author and version its manifest names. The catalog then shows
the package's own name, author and access and gives the listed one as `replacement`, as for an
official id (§3), and the page marks it "not the reviewed one". Update puts the listed one in its
place and carries nothing over from the old package's folder. An update of a marked one keeps what
the extension downloaded for itself, and is refused when the list has an earlier version than the
installed one, unless the installed one cannot start.

Being on the list gives an extension nothing else. It is not marked official, so its page is not
trusted with regular users (§7); it is not among the updates on Irori's own device; and restoring a
backup does not install it again. Update is offered on the page, when the list has a later version.
Installing or updating one always asks first, on the page and on the command line. Both show its
author, licence, source, everything it asks for and what it opens without a sign-in, and say that the listed version was reviewed
and that Irori does not limit an extension to the access it declares. A script passes `--yes`, or
`--approve-full-access` for one that has full access or makes Irori reachable from the internet.

An extension installed from an address, or whose entry has been removed from the list, stays on the
page in the same section for as long as it is installed, so it can be set up and uninstalled there.
One that was installed from the list, and is no longer on it, is marked "taken off the list" there and
in `irori extensions list` (`taken_off` in the catalog).

To try an entry before proposing it, start Irori with `IRORI_COMMUNITY_LIST=<file>`: it reads that
file instead of the list it was built with, and logs a warning at start for each entry that can't
be used.

## 4. Example

```toml
[extension]
id = "switchbot"
name = "SwitchBot"
version = "0.3.0"
irori = ">=1.10.0"
description = "SwitchBot plugs, meters, and curtains, through the SwitchBot cloud API."
author = "Sam Example"
license = "Apache-2.0"
source = "https://github.com/example/irori-switchbot"
config_schema = "config.schema.json"

[[contributes.protocol]]
iot_class = "cloud_polling"
entity_kinds = ["switch", "sensor"]
run = { command = "bin/switchbot" }

[permissions]
network = ["api.switch-bot.com"]
```

More, valid and invalid, in `fixtures/types/extension-manifest/`.

## 5. `[extension]`

| Field | Type | Required | Notes |
|---|---|---|---|
| `id` | slug (`^[a-z0-9]+(_[a-z0-9]+)*$`, 1–64 chars) | yes | Also the id of the protocol it contributes (D25), so it appears in `Device.protocol`. `assistant`, `backup` and `users` are reserved for Irori ([config.md](config.md) §3.4): a package with one of them is not installed or started |
| `name` | `Name` | yes | Shown in the UI |
| `version` | version, see below | yes | |
| `irori` | requirement, see below | yes | Which versions of Irori it works with |
| `description` | 1–500 chars, one line | no | |
| `author` | `Name` (1–100 chars) without invisible or direction-changing characters | no | Who wrote it: a person, a group or a company. The joiners that some scripts and emoji are written with are allowed after another character |
| `license` | [SPDX expression](https://spdx.github.io/spdx-spec/v3.0.1/annexes/spdx-license-expressions/), at most 255 chars | no | `Apache-2.0`, `(MIT OR Apache-2.0) AND BSD-3-Clause`. Operators in capitals, one space between words. A licence that isn't on SPDX's list is `LicenseRef-<name>` |
| `source` | `https://` address, at most 255 chars | no | The repository its source code is in. No user name in it |
| `config_schema` | package path | no | JSON Schema (draft 2020-12) for its settings. External extensions only: a built-in extension's schema is generated from its Rust config type. The settings form also reads a few keywords of its own: `writeOnly` (a secret: kept in `secrets.toml`, never sent back; the page is told only that one is saved), `format: "serial-port"` (offer the ports plugged in), `format: "hex"` (checked as hex before saving, spaces taken out), `x-irori-warn: {"starts_with": "<text>", "except_starts_with": ["<text>", …], "text": "<warning>"}` (a warning beside a text field while its value starts with that text, ignoring case, unless it starts with one of the optional exceptions, such as an `http://` address on this machine), `x-irori-secret-for: "<setting>"` on a secret (the secret belongs to that ordinary setting, such as a token to an address: saving a different value for the setting removes the stored secret unless the same save gives a new one, and the form says it needs entering again; a first value for the setting, the same value, and any other setting leave it alone), and `x-irori-group: "<name>"` (drawn with the other fields naming the same section, folded on the settings page; a form that asks for those fields, such as adding a device, opens it while nothing in it is saved). The schema's top-level `description`, if any, is shown above the form as a guide: a blank line starts a paragraph, and only an address written `<https://…>` becomes a link |
| `icon` | package path | no | A square SVG shown beside the extension and its devices. Always displayed as an image (`<img>`, served with a no-script content policy), never inlined into a page. A built-in extension embeds the same file (`Protocol::ICON`), and the two must agree. Irori's binary also carries each official extension's icon, so the Extensions page shows it before Install; a running extension's own icon is served first |
| `entity_format` | integer ≥ 1 | no | The entity format it reads through the API (registry, states, history, events, its page's bridge). Default 1, the first. Irori sends it entities and states in that format, leaving out kinds and fields added since: see below |
| `inbound` | bool | no | The program connects to Irori instead of Irori starting it (`docs/specs/api.md` §6). No `run` command. Only a protocol or an automation engine. Default false |

**Author, licence and source** are what an author says about their own extension. The Extensions page
shows them, and so does the question before a package is installed by its address, with "not given"
for one that is left out. They are shown as given: Irori checks their form, not that they are true,
and not whether a licence's identifier is on SPDX's list, which grows after a release of Irori. An
official extension's are in its manifest and once for all of them in `extensions/official.toml`; a
test keeps the two the same. Irori 1.10.0 is the first that knows these fields and an older one
refuses the manifest, so a manifest that has any of them says `irori = ">=1.10.0"`.

**Versions** are [Semantic Versioning](https://semver.org) `MAJOR.MINOR.PATCH` with an optional
pre-release: `1.4.0`, `0.3.0-beta.1`. No build metadata (`+abc`), so two equal versions are
always spelled the same. Each number has at most 9 digits; at most 64 characters in total.

**The `irori` requirement** is `>=A.B.C`, or `>=A.B.C, <X.Y.Z` with the upper bound above the
lower. That's all: one way to write each range, and nothing to misread. Before 1.0, minor
versions may break extensions, so extensions should cap the next minor (`>=0.1.0, <0.2.0`). A
pre-release of Irori counts as its release: `0.2.0-dev` satisfies `>=0.2.0`. A build that isn't a release is
always a development build of the next one (`crates/irori-types/next-release`, e.g. `0.7.0-dev`),
so extensions built beside it can require the version they'll ship with.

An extension in Rust builds against `irori-types` and `irori-protocol`, whose version is not
Irori's. [crates/CHANGELOG.md](../../crates/CHANGELOG.md) lists the requirement to write for each
version of them.

An extension whose requirement doesn't match the running Irori isn't started; it shows as
`failed` with the reason, e.g. `requires Irori >=0.2.0, this is 0.1.0`.

**Entity formats.** Extensions parse what they're sent strictly, as Irori does, so one built
before a kind or a field existed can't read it: an unknown kind in an entity id, or an unknown
field, fails the whole message, and an engine whose registry fails stops. So each extension says
which format it reads, and Irori converts down (`irori_types::format`):

| Format | Adds |
|---|---|
| 1 | `light`, `switch`, `sensor`, `binary_sensor` |
| 2 | `entity_category` on entities, `options` on text sensors, Home Assistant's full sensor and binary sensor class lists (a first-format reader gets the classes it had: `presence` as `occupancy`, a class it never had left out) |
| 3 | `number` |
| 4 | `select` |
| 5 | `text` |
| 6 | `button` |
| 7 | `event` |
| 8 | `cover` |
| 9 | `lock` |
| 10 | `fan` |
| 11 | `valve` |
| 12 | `siren` |
| 13 | `climate` |
| 14 | `water_heater` |
| 15 | `humidifier` |
| 16 | `media_player` |
| 17 | `update` |
| 18 | `alarm_control_panel` |
| 19 | `date`, `time`, `datetime` |
| 20 | `vacuum` |
| 21 | `lawn_mower` |
| 22 | `scene` |
| 23 | `device_tracker` |
| 24 | `timer` |
| 25 | `schedule` |
| 26 | `camera` |
| 27 | Cameras' `live`, `qualities`, `pan_tilt`, `zoom` and `presets`, and their state's `presets` (an older reader gets cameras without them) |
| 28 | `image`, `notify`, `remote`, `weather`, `calendar`, `todo` |
| 29 | Water heaters' modes of their own, beside Home Assistant's (`manual_heating`); an older reader isn't sent a water heater that has one, nor a state in one |
| 30 | `description` and `table` on entities (an older reader gets entities without them) |
| 31 | To-do lists' `update` and `remove`, and their state's `items`; a calendar state's `next` (an older reader gets both kinds without them) |

A reader of an older format isn't sent entities of newer kinds at all (nor their states, history
or changes), and is sent the others without the newer fields or values. Every change to what an
entity or state looks like on the wire adds a format: a new kind or field, and also a new value
in a list that already exists (a class, a mode), since a strict reader fails on that too. An extension raises its `entity_format` once it has
learned what the new one adds.

**Package paths** (`config_schema`, `run.command`) are relative to the package root: `/`-separated
names of letters, digits, `.`, `_`, `-`, where no name starts with `.`. So a path can't point
outside the package, and there are no hidden files.

## 6. `[contributes]`

One list per contribution kind, written as TOML arrays of tables (`[[contributes.protocol]]`).

| Kind | Status | What it is |
|---|---|---|
| `protocol` | **Phase 1**, specified below and in [protocols.md](protocols.md) | Brings in devices and entities — MQTT, ESPHome, Zigbee, Matter, or a vendor API |
| `dashboard` | **Specified** in [dashboards.md](dashboards.md) §10. Needs `irori = ">=1.11.0"`: an older core ignores it with a warning | A dashboard, listed with the home's own |
| `card` | Reserved | A visualization used inside dashboards |
| `app` | **Specified** in [automations.md](automations.md) §B1, §B3 | A page of its own in the sidebar, served from the package |
| `automation` | **Specified** in [automations.md](automations.md) §B1, §B2 | An automation engine. The core does not ship one; engines are installed as extensions |

### 6.1 Protocol

| Field | Type | Required | Notes |
|---|---|---|---|
| `iot_class` | `local_push` \| `local_polling` \| `cloud_push` \| `cloud_polling` | yes | Shown as a badge; `cloud_*` means it needs the internet (D24) |
| `entity_kinds` | list of entity kinds, at least one, no repeats | yes | The kinds it creates. It must handle the standard services of each ([protocols.md](protocols.md) §6) |
| `run` | `{ command = <package path>, args = [<string>…] }` | external only | How the core starts it. Built-in extensions leave it out |
| `unpairs` | bool | no | Removing one of its devices takes it off the protocol's network too ([protocols.md](protocols.md) §5.1) |
| `answer_within_seconds` | integer 1–120 | no | How long the core waits for its answer to a service call, for devices that take a while (a car that has to wake first). Default 10 ([protocols.md](protocols.md) §7.3) |
| `setup` | list of 1 to 8 titles (1–100 chars each) | no | The steps that set it up, in order, for a protocol whose setup is more than its settings form. The first is that form. They are shown as one flow in its settings window ([protocols.md](protocols.md) §6.6) |
| `missing_hint` | string (1–300) | no | What to check when a device isn't found. Shown on its "+ Add device" screen with a button that opens its settings |
| `answers` | list of extension ids, no repeats | no | The extensions that may ask it questions about what it bridges, e.g. `["automations"]` ([protocols.md](protocols.md) §5.5). Nobody else may. Needs `irori = ">=1.9.0"`: an older core refuses the field |
| `tidies_up` | bool | no | Removing it first asks it to undo what it changed outside Irori; an error keeps it installed unless the owner uninstalls it anyway ([protocols.md](protocols.md) §5.6). Needs `irori = ">=1.9.0"`: an older core refuses the field |
| `webhook` | bool | no | A vendor's cloud may send it messages at `/api/webhooks/<id>/<token>`, with nobody signed in. The Extensions page says so for an installed extension, and `install-url` says so before it installs one. It must check the token itself ([protocols.md](protocols.md) §5.8). Needs `irori = ">=1.10.0"`: an older core refuses the field |
| `keeps` | array of `{ key, label }` (up to 8) | no | Stored values that stay after an uninstall, for the next install, because a new value means work outside Irori: a private key that a website and a car trust. `label` tells the owner what it is, and the owner can delete it too ([protocols.md](protocols.md) §5.10). Only for an official extension. Needs `irori = ">=1.10.0"`: an older core refuses the field |
| `public_file` | file name (1–128 chars) | no | It publishes one small text file at `/.well-known/appspecific/<name>`, which anyone who can reach Irori can read. The Extensions page and `install-url` say so ([protocols.md](protocols.md) §5.9). Needs `irori = ">=1.10.0"`: an older core refuses the field |
| `history` | bool | no | It can lend the history the system it bridges kept before Irori did, and is asked for it ([protocols.md](protocols.md) §5.7) |
| `actions` | list of `{ id, label, seconds?, place?, ways?, answer_within_seconds?, on_open? }` | no | Buttons on its "+ Add device" screen, on the network map with `place = "network"`, or in its settings with `place = "account"` (signing in to a vendor's account), or inside a setup step with `place = "setup"`. `ways = [{ id, label, hint?, fields?, settings? }]` makes it a form: a choice of way, the settings that way changes, and lines of text (`fields = [{ id, label, hint?, placeholder?, secret?, landing? }]`, `secret` for a password, `landing` for the address a vendor's sign-in sends the person back to); `answer_within_seconds` (1–300) is how long the core waits for the answer ([protocols.md](protocols.md) §5.1); `on_open = true` runs a plain action once each time its "+ Add device" screen opens, with no button (a search) |

**At most one protocol per extension** in this version (D25). The protocol's id is the
extension id.

**At most one process per extension**: it contributes a `protocol` or an `automation`, not both.
An `app` or a `dashboard` can accompany either, or come alone ([automations.md](automations.md) §B1).

### 6.2 Kinds this version doesn't implement

An extension may contribute kinds a given Irori doesn't implement: the reserved ones above, or
kinds added in a later Irori. This version **reads them, ignores them, and shows a warning**
(`contributes.card isn't supported by this version of Irori yet; ignoring it`); they're
never an error. So an extension can ship a card for newer Irori and still provide its
protocol on older ones.

They must still be lists of tables. Their fields aren't checked until the version that
implements them.

**Everything else unknown is an error.** An unknown field in `[extension]`, `[permissions]`, or
a protocol entry, or an unknown top-level table, is almost always a typo, so it fails loudly.
A manifest that needs a newer Irori for such a field says so in `irori`.

### 6.3 What the settings form understands

The form is drawn from `config_schema`. Besides the usual JSON Schema (`title`, `description`,
`default`, `enum`, `minimum`, `maximum`, `required`), it has these for choosing entities, for rows
and for the order. They need Irori 1.11.0; an older one shows a text field, or leaves the setting
out.

| In the schema | In the form |
|---|---|
| `"type": "string", "format": "entity"` | A list of the home's entities, with device, room and value. An entity that is gone stays, shown as gone |
| An array of those | Several entities, with **Remove** for each |
| `"x-irori-entity": { kind, device_class, state_class, words }` | Only entities of that kind, with one of those classes. Those with one of the `words` in their name come first. For an array, it goes beside `items` |
| `"type": "string", "format": "date"` | A date |
| An array of flat objects | Rows, with **Add** and **Remove** |
| `"x-irori-order": 1` | The place in the form. Fields without one come after those that have it |
| `"x-irori-group": "…"` | A heading over the fields of that group |
| `"x-irori-dashboard": true` | Nothing in the form. The setting is given to the extension's dashboard ([dashboards.md](dashboards.md) §10) |

Clearing an optional field removes it from `extensions/<id>.toml`. In `POST
/api/extensions/<id>/settings`, `null` does that.

**With a program**, it checks the values when it starts, and says what is wrong with them. **With
no program**, Irori checks them against the schema before it saves them, and refuses the save with a
sentence that names the setting.

## 7. `[permissions]`

Everything defaults to no access. The owner sees the list when adding the extension, and any
increase on update needs approval again (D23).

| Field | Type | Grants |
|---|---|---|
| `lan` | bool | Devices on the local network: private and link-local addresses, and mDNS (`.local` names, service discovery) |
| `bluetooth` | bool | Bluetooth devices near the machine, through its adapter: scanning for their adverts, and connecting to them. On Linux that's BlueZ over D-Bus (`bluetoothd` running; in Docker, `/run/dbus` mounted) |
| `network` | list of hosts, no repeats | These internet hosts. A lowercase hostname with a domain (`api.switch-bot.com`), or `*.example.com` for every subdomain. Not IP addresses or local-network names (`.local`, `.home.arpa`, `.internal`, `.lan`, `.home`), which need `lan`, so local access can't hide behind this permission |
| `serial` | list of `/dev/…` paths, no repeats | These serial or USB devices, e.g. `/dev/ttyUSB0` |
| `host_fs` | list of paths, no repeats | These files and folders. `$CONFIG` and `$DATA` (optionally `/sub/path`) are Irori's own folders; any absolute path (`/`, `/home/pi`) is outside them |
| `host_shell` | bool | Running commands on the machine |
| `expose` | bool | Making Irori reachable from the internet. The core runs such an extension only while an owner has a password (below) |
| `api` | list of scopes, no repeats | Irori API access beyond its own devices: `registry:read`, `states:read`, `events:read`, `services:call`, `history:read` ([automations.md](automations.md) §B2) |

**No permission is needed** for what every protocol extension does: creating and updating its own
devices and entities, reporting their state, and handling service calls for them.

**People.** `[[contributes.app]] users = true` is a permission of a different kind: it lets
regular users open the page, and trusts the extension to limit what they can do there
([access.md](access.md) §4.1). Until permissions are approved one by one (ROADMAP C26) it is
honoured for packages put there by an official install only (not for any package that calls
itself by an official id), so there is nothing for an owner to approve yet; when approval lands,
the prompt says it in plain words with the rest.

**Full access.** `host_shell = true`, or any `host_fs` path outside `$CONFIG` and `$DATA`, means
the extension can do anything on the machine. The UI and CLI must say that in those words, and
only the owner can approve it. A terminal app is honest about what it is instead of hiding it.

**Reachable from the internet.** `expose = true` is a promise from the extension and a rule for
the core, which enforces it. While no owner of the home has a password, the core does not start the
extension's program: its status is `waiting`, with the reason. When the last such password goes, the
core stops the program and everything it started, as if the extension were turned off. The program gets
`IRORI_URL`, Irori's address on this machine (`http://127.0.0.1:8480`). While one runs, the server
believes the visitor's address in Cloudflare's headers, from a request that comes from this machine
([config.md](config.md) §3.5). Irori 1.10.0 is the first that knows `expose`, so a manifest that has it
says `irori = ">=1.10.0"`. A built-in extension cannot have it: there is no program to hold back.
A package that has it is installed or updated only after an approval, as one with full access is. The
page and the CLI say which of the two an extension has. An approval covers only what was shown.

**Enforcement.** API scopes are enforced on every engine request over the wire
([automations.md](automations.md) §B2) and by the shell's bridge for app pages (§B4). `lan`, `bluetooth`,
`network`, `serial`, and host access are what the author declares. They are recorded, shown and
approved, and not enforced: an extension's process can do what Irori's own user can. The UI must not
suggest otherwise. Irori relies on review instead (§3.1), and whoever installs a package from an
address accepts the risk.

## 8. Lifecycle

What the UI and CLI show for each extension and each of its contributions:

```mermaid
stateDiagram-v2
    [*] --> disabled: added, not enabled
    disabled --> needs_setup: enabled, a required setting is unset
    disabled --> starting: enabled
    needs_setup --> starting: the setting is given
    needs_setup --> disabled: disabled
    starting --> running
    starting --> failed: incompatible, bad config, crashed
    running --> degraded: reports a problem
    degraded --> running: recovers
    running --> failed: crashed
    degraded --> failed: crashed
    failed --> starting: automatic retry (backoff)
    running --> disabled: disabled
    degraded --> disabled: disabled
    failed --> disabled: disabled
```

| State | Meaning | Reason shown |
|---|---|---|
| `disabled` | Turned off in `irori.toml` (`[extensions] disabled`) | — |
| `needs_setup` | Never started: a setting its own `config_schema` marks required is unset. Not a failure, and not retried — only a person can fix it, so the core waits for the setting instead of restarting into the same crash | Which settings are missing |
| `starting` | Being set up | — |
| `running` | Working | — |
| `degraded` | Working, with a problem it reported, e.g. one of four devices unreachable | The extension's own message |
| `failed` | Not working | Why, e.g. `requires Irori >=0.2.0`, an invalid setting, or the crash; plus when the next retry is |

An extension's state is the worst of its contributions'. Supervision and retries are in
[protocols.md](protocols.md) §3.

### 8.1 A reason is something a person can act on

**A state a person can see must come with a reason they can do something about.** `exited exit
status: 1` is not one: it says what the operating system observed and nothing about what went
wrong. Neither is a reason that only exists in a terminal log the owner of a Pi in a cupboard
will never read.

So, for every extension run as its own process:

- Its **stderr is piped, never inherited**, and the host reads it continuously — an unread pipe
  fills and the extension blocks on its own next line of output — keeping the most recent lines
  and echoing each to Irori's log. Both views show the same lines: this extension's own at
  `GET /api/extensions/<id>/log` (below), and in Irori's own log on the Settings page, tagged
  with the extension the line came from.
- A **failure's reason is the host's own description plus the extension's last words**:
  `exited exit status: 1 — couldn't open /dev/ttyUSB0: No such file or directory`. The extension
  itself nearly always printed the real reason a moment before dying.
- The rest of what it said is at **`GET /api/extensions/<id>/log`**, and behind a link on its
  card, so one line on the card never has to be the whole story.
- A state that only a person can clear says so as itself rather than as a crash — that is what
  `needs_setup` is, rather than letting the extension fail its own deserialization and reporting
  the exit status.

A built-in extension has no process and so no output of its own; its failures arrive as a
`ProtocolError` whose message is the reason directly.

## 9. Validation

Same layers as [entities.md](entities.md) §7:

1. **JSON Schema** (`schemas/extension-manifest.schema.json`): shapes, patterns, enums, unknown
   fields, at most one protocol, no repeated list items.
2. **Rust types** (`irori-types`): everything above, plus what JSON Schema can't express: the
   `irori` upper bound must be above the lower (`*.schema-allows.toml` in the fixtures).
   `description` is one line: no control characters and no Unicode line or paragraph separators.
3. **When loading** (the core's extension host): the `irori` requirement matches this version;
   built-in extensions have no `run`, external ones do; `config_schema` exists and is a valid
   schema; the id isn't taken by another extension.

Warnings for ignored contribution kinds come from layer 2 (`ExtensionManifest::warnings`).

## 10. Not in this spec (on purpose)

| Topic | Where it's decided |
|---|---|
| Protocol lifecycle, services, and messages | [protocols.md](protocols.md) |
| Turning extensions off, and where their settings live | [config.md](config.md) §3.4–3.5. Approved permissions: planned for `extensions/<id>.toml` |
| Signing | Phase 3 (ROADMAP C26) |
| Dashboard and card fields | The phases that build them (§6) |
| Automation and app fields, engine wire operations | [automations.md](automations.md) |
| Namespaced ids (`author.switchbot`) | ROADMAP open question 12, before the list (§3.1) opens. Until then the review of an entry keeps ids apart |
| A homepage beside `source` | Later, when an extension needs one |

## 11. Changes from the roadmap draft

ROADMAP M0.6 sketched the manifest. This spec changes it:

- **`services` is gone from the protocol entry.** Declaring `entity_kinds` already says which
  standard services it handles ([protocols.md](protocols.md) §6). Custom services are an
  open question there.
- **`lan` is its own permission**, separate from `network`. Local devices (ESPHome, Hue bridges)
  have addresses the author can't know in advance, and "on your network" versus "on the internet"
  is the distinction the owner cares about.
- **`irori` is written in full**, `>=0.1.0` rather than `>=0.4`, and only as `>=` with an
  optional `<`.

## 12. Open questions

1. **Reserved ids.** Should ids like `irori`, `core`, or `system` be reserved, so an extension
   can't look like part of Irori in logs and contexts? Likely yes; decide in M1.1. `assistant`,
   `backup` and `users` already are, because of their tables in `secrets.toml` (§5).
2. **Permission granularity for `lan`.** Is "the whole local network" enough, or should an
   extension be able to ask for a subnet or specific addresses? Only of use if access is ever enforced.
