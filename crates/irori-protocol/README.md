# irori-protocol

The SDK for writing an [Irori](https://github.com/irori-org/irori_os) extension in Rust. An
extension is a program that Irori starts; this crate has the `Protocol` trait to implement and
`serve`, which exchanges messages with Irori over standard input and output.

```toml
[dependencies]
irori-protocol = "0.1"
```

- [A complete small extension](https://github.com/irori-org/irori_os/tree/main/fixtures/outside-extension)
- [The extension manifest and package](https://github.com/irori-org/irori_os/blob/main/docs/specs/extensions.md)
- [What a protocol does and the messages it sends](https://github.com/irori-org/irori_os/blob/main/docs/specs/protocols.md)

The version is not Irori's. The
[changelog](https://github.com/irori-org/irori_os/blob/main/crates/CHANGELOG.md) lists which Irori
versions each one works with, and the `irori = ">=…"` line to put in the manifest.

While the version is below 1.0, a new middle number (0.1 to 0.2) may need changes in your code.
