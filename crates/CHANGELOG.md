# Changelog: `irori-types` and `irori-protocol`

The two crates an extension builds against. They share one version, which is not Irori's: Irori
1.10.0 and crates 0.1.0 are separate numbers. Irori's own changes are in its
[releases](https://github.com/irori-org/irori_os/releases).

## Which Irori each version works with

Put the line for your crate version in `[extension]` of `irori-extension.toml`:

| Crates | Works with Irori | In the manifest |
|---|---|---|
| 0.1.x | 1.10.0 and later | `irori = ">=1.10.0"` |
| 0.2.x | 1.10.0 and later | `irori = ">=1.10.0"` |

The lower bound is the Irori release the crates were made with. An older Irori refuses messages
and manifest fields it does not know, so an extension that uses one would fail there. A later
Irori still runs an extension built with older crates; if a release ever ends that, the row gets
an upper bound (`>=1.10.0, <X.Y.Z`).

## What a version number means

Below 1.0, Cargo treats the middle number as the breaking one:

- **0.1.0 → 0.2.0**: code that built against the old version may need changes. A new kind of
  entity counts, and so does a new field on most structs, such as `LightState`, so expect this
  often. A new optional field on `DeviceDescription`, `EntityDescription` or `StateReport` does
  not: they are built with `new` and `with_…`, which leave out what the code doesn't set.
- **0.1.0 → 0.1.1**: additions and fixes; existing code still builds, and every Irori in the 0.1.x
  row still works with it.

An addition that needs a newer Irori than the row says, such as a new message or manifest field,
also raises the middle number, even if existing code still builds. It gets a row of its own, so a
row is true for every version in it.

`irori-protocol` re-exports `irori-types` as `irori_protocol::types`, so a breaking change to one
is a breaking change to both. That is why they share a version.

## 0.2.0 (not yet published)

- **Breaking:** `EngineClient::call_service` takes a `run_name` between `run_id` and `parent_id`,
  and `FromExt::CallService` has a field for it: what people know the run by, such as the name of
  a flow. Pass `None` if there is no name. Irori 1.10.0 ignores the name.
- **Breaking:** `contributes.dashboard` in the manifest is a dashboard an extension brings, as
  `DashboardContribution { path }`, and at most one. Before, it was reserved. Irori 1.10.0 ignores it
  with a warning. An extension that needs it says `irori = ">=1.11.0"`.

## 0.1.0 (not yet published)

First version. The `Protocol` trait, `serve`, the extension wire messages, the manifest types and
the entity kinds, as of Irori 1.10.0.
