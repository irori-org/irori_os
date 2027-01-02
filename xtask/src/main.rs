//! Repository automation, run as `cargo xtask <command>`.

mod crates;
mod demo;
mod deps;
mod docs;
mod extension_index;
mod package;
mod schemas;
mod ui;

use anyhow::bail;

const USAGE: &str = "usage: cargo xtask <command>

commands:
  check-deps        enforce the crate dependency rules (ROADMAP §2.1)
  check-crates      build an extension outside the workspace against irori-types and irori-protocol
                    as they would be published, and check their version and changelog, for
                    the next Irori release or the one named (--release <version>)
  check-crate-changes  check neither breaks its published interface without a new version
                    (needs cargo-semver-checks)
  check-docs        check the documented default features against the binary's manifest
  schemas [--check] write JSON Schemas from irori-types to schemas/, or check they're fresh
  ui                build the web UI (crates/irori-ui) into the folder the binary embeds
  demo              put the UI last built and its faked server in demo/dist (demo/README.md)
  package           build every official extension, or one (--only <id>), and pack each as a
                    release asset
  extension-tag     check a tag that releases one extension (ext-<id>-v<version>) and say what
                    it releases
  extension-index   describe a release's extension packages, or merge those descriptions into the
                    index Irori finds updates in
  install           build the UI, then install the binary so `irori run` works anywhere";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-deps") => deps::run(),
        Some("check-crates") => match &args[1..] {
            [] => crates::check(None),
            [flag, release] if flag == "--release" => crates::check(Some(release)),
            other => bail!("unexpected arguments to `check-crates`: {other:?}\n\n{USAGE}"),
        },
        Some("check-crate-changes") => crates::check_changes(),
        Some("check-docs") => docs::run(),
        Some("ui") => ui::run(),
        Some("demo") => demo::run(),
        Some("install") => ui::install(),
        Some("package") => package::run(),
        Some("extension-tag") => match &args[1..] {
            [tag] => extension_index::tag(tag),
            _ => bail!("`extension-tag` takes one tag\n\n{USAGE}"),
        },
        Some("extension-index") => extension_index::run(&args[1..]),
        Some("schemas") => match &args[1..] {
            [] => schemas::run(false),
            [flag] if flag == "--check" => schemas::run(true),
            other => bail!("unexpected arguments to `schemas`: {other:?}\n\n{USAGE}"),
        },
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}
