# irori-types

The types [Irori](https://github.com/irori-org/irori_os), a smart home core, shares with its
extensions: devices, entities and their typed state, service calls, and the extension manifest.
It builds for native targets and for `wasm32-unknown-unknown`.

An extension usually depends on
[`irori-protocol`](https://github.com/irori-org/irori_os/tree/main/crates/irori-protocol), which
re-exports this crate as `irori_protocol::types`.

The version is not Irori's. The
[changelog](https://github.com/irori-org/irori_os/blob/main/crates/CHANGELOG.md) lists which Irori
versions each one works with.
