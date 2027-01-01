//! Builds "Try Irori" (`demo/`): the real web UI with a server faked in the browser, as a folder
//! any static file host can serve from its root.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};

/// Where it goes. Build output, so not in the repository.
const OUT: &str = "demo/dist";

/// The home's dashboard, one of `examples/dashboards`. `demo/record.mjs` names it too.
const DASHBOARD: &str = "at_a_glance";

/// The scripts that run before the page, in this order.
const SCRIPTS: [&str; 7] = [
    "demo/history.js",
    "demo/boards.js",
    "demo/helpers.js",
    "demo/home_assistant.js",
    "demo/engine.js",
    "demo/chat.js",
    "demo/fake.js",
];

/// Irori's own rules for helpers and the floorplan, for the browser. Not in the workspace, like
/// the UI: it has the one target.
const RULES: &str = "demo/rules/Cargo.toml";
const RULES_TARGET: &str = "wasm32-unknown-unknown";

/// The Automations extension's own engine, for the browser. It uses files and a clock, which
/// `demo/engine.js` gives it as WASI. Outside the workspace for the same reason.
const ENGINE: &str = "demo/automations/Cargo.toml";
const ENGINE_TARGET: &str = "wasm32-wasip1";

/// The Automations extension's page, which `cargo xtask ui` builds too, and where Irori serves it.
const PAGE: &str = "extensions/automations/app/dist";
const PAGE_AT: &str = "pages/automations";

/// Names the address of the assistant's relay (`demo/assistant/worker.mjs`), or its path when it is
/// on the demo's own address. Without it the demo has no assistant.
const RELAY: &str = "DEMO_ASSISTANT_URL";

/// What the demo needs of `extensions/official.toml`.
#[derive(serde::Deserialize)]
struct Official {
    extension: Vec<OfficialExtension>,
}

#[derive(serde::Deserialize)]
struct OfficialExtension {
    id: String,
    source: String,
}

/// Uses the UI `cargo xtask ui` built last.
pub fn run() -> anyhow::Result<()> {
    let root = crate::ui::workspace_root();
    let out = root.join(OUT);
    let relay = std::env::var(RELAY).ok().filter(|url| !url.is_empty());
    let programs = Programs {
        rules: compile(&root, RULES, RULES_TARGET, "demo_rules.wasm")?,
        engine: compile(&root, ENGINE, ENGINE_TARGET, "demo_automations.wasm")?,
    };
    build(&root, &out, relay.as_deref(), &programs)?;
    match &relay {
        Some(url) => println!("its assistant asks {url}"),
        None => println!("without an assistant ({RELAY} is not set)"),
    }
    println!(
        "demo built in {}\nIt has to be served from the root of its address. To try it here:\n\n    \
         node demo/serve.mjs\n\n\
         then open http://127.0.0.1:8570/",
        out.display()
    );
    Ok(())
}

/// What the demo compiles for the browser, and where it is.
struct Programs {
    rules: PathBuf,
    engine: PathBuf,
}

/// Compiles one of them and answers where it is.
fn compile(root: &Path, manifest: &str, triple: &str, file: &str) -> anyhow::Result<PathBuf> {
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = std::process::Command::new(cargo)
        .args(["build", "--release", "--locked", "--target", triple])
        .arg("--manifest-path")
        .arg(root.join(manifest))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .context("cargo did not start")?;
    if !status.success() {
        bail!("{manifest} did not compile. It needs `rustup target add {triple}`");
    }
    Ok(target.join(triple).join("release").join(file))
}

fn build(root: &Path, out: &Path, relay: Option<&str>, programs: &Programs) -> anyhow::Result<()> {
    let ui = root.join("crates/irori/ui");
    let index = std::fs::read_to_string(ui.join("index.html"))
        .context("the UI isn't built: run `cargo xtask ui` first")?;
    let page = root.join(PAGE);
    if !page.join("index.html").is_file() {
        bail!("the Automations page isn't built: run `cargo xtask ui` first");
    }
    let scripts = SCRIPTS
        .map(|file| std::fs::read_to_string(root.join(file)))
        .into_iter()
        .collect::<Result<String, _>>()?;
    let fake = format!("const demoRelay = {};\n{scripts}", relay_address(relay)?);
    let index = with_fake(&index, &fake)?;

    if out.exists() {
        std::fs::remove_dir_all(out)?;
    }
    std::fs::create_dir_all(out.join("demo"))?;
    for entry in std::fs::read_dir(&ui)? {
        let entry = entry?;
        let name = entry.file_name();
        // The compressed copies are for Irori's own server. A static host makes its own.
        let copy = [".gz", ".br", ".gitkeep"]
            .iter()
            .any(|end| name.to_string_lossy().ends_with(end));
        if entry.file_type()?.is_file() && !copy {
            std::fs::copy(entry.path(), out.join(name))?;
        }
    }
    std::fs::write(out.join("index.html"), &index)?;
    // GitHub Pages serves this for an address with no file, such as `/devices/demo_lamp`: the
    // page reads the address and shows the right screen.
    std::fs::write(out.join("404.html"), &index)?;
    // Cloudflare reads this and doesn't serve it. A dashboard's frame is another origin to the
    // browser, and loads its files from here.
    std::fs::write(
        out.join("_headers"),
        "/*\n  Access-Control-Allow-Origin: *\n",
    )?;
    std::fs::copy(
        root.join("demo/snapshot.json"),
        out.join("demo/snapshot.json"),
    )?;
    std::fs::copy(&programs.rules, out.join("demo/rules.wasm"))?;
    std::fs::copy(&programs.engine, out.join("demo/automations.wasm"))?;
    // An extension's page runs in a frame, without the fake. It asks the page around it.
    let app = out.join(PAGE_AT);
    std::fs::create_dir_all(&app)?;
    for entry in std::fs::read_dir(&page)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), app.join(entry.file_name()))?;
        }
    }
    // What the assistant is told about writing a dashboard.
    std::fs::copy(
        root.join("crates/irori/dashboards/guide.md"),
        out.join("demo/guide.md"),
    )?;
    // The page loads an extension's icon as an image, which the fake can't answer.
    let official: Official = toml::from_str(&std::fs::read_to_string(
        root.join("extensions/official.toml"),
    )?)?;
    for extension in official.extension {
        let icons = out.join("api/extensions").join(&extension.id);
        std::fs::create_dir_all(&icons)?;
        std::fs::copy(
            root.join(&extension.source).join("icon.svg"),
            icons.join("icon.svg"),
        )
        .with_context(|| format!("the icon of {}", extension.id))?;
    }
    // A dashboard is a page of its own in a frame, which loads its files and Irori's script
    // without the fake. What it says to the home goes through the page around it.
    let board = out.join("boards").join(DASHBOARD);
    std::fs::create_dir_all(&board)?;
    let files = root.join("examples/dashboards").join(DASHBOARD);
    for entry in std::fs::read_dir(&files).with_context(|| files.display().to_string())? {
        let entry = entry?;
        // Irori doesn't serve a dashboard's description either.
        if entry.file_name() != "dashboard.toml" {
            std::fs::copy(entry.path(), board.join(entry.file_name()))?;
        }
    }
    let script = out.join("irori/v1");
    std::fs::create_dir_all(&script)?;
    std::fs::copy(
        root.join("crates/irori/dashboards/irori.js"),
        script.join("irori.js"),
    )?;
    Ok(())
}

/// The relay's address as JavaScript. A visitor's question goes there, so it is not sent in the
/// clear, except to this machine.
fn relay_address(relay: Option<&str>) -> anyhow::Result<String> {
    if let Some(url) = relay
        && !(url.starts_with('/') && !url.starts_with("//"))
        && !["https://", "http://127.0.0.1:", "http://localhost:"]
            .iter()
            .any(|start| url.starts_with(start))
    {
        bail!("{RELAY} has to start with https://, or with / for the demo's own address");
    }
    Ok(serde_json::to_string(&relay)?)
}

/// The UI's page, with the fake first in its head. A plain script, so it has run before the
/// page's own module does, and written into the page, so a browser can't pair a new page with an
/// old copy of it.
fn with_fake(index: &str, fake: &str) -> anyhow::Result<String> {
    let Some((before, after)) = index.split_once("<head>") else {
        bail!("the UI's index.html has no <head>");
    };
    if fake.contains("</script") {
        bail!("demo/fake.js would end its own <script>");
    }
    Ok(format!("{before}<head>\n<script>\n{fake}</script>{after}"))
}

#[cfg(test)]
mod tests {
    use irori_types::{Area, Device, Entity, EntityState, Floor, Floorplan, User};
    use serde_json::Value;

    use super::{Programs, SCRIPTS, build, relay_address, with_fake};

    fn snapshot() -> Value {
        serde_json::from_str(include_str!("../../demo/snapshot.json")).expect("it is JSON")
    }

    fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
        serde_json::from_value(value.clone()).expect("the types still read it")
    }

    #[test]
    fn the_snapshot_is_still_what_the_types_say() {
        let snapshot = snapshot();
        let home = &snapshot["home"];
        let devices: Vec<Device> = read(&home["devices"]);
        let entities: Vec<Entity> = read(&home["entities"]);
        let states: Vec<EntityState> = read(&home["states"]);
        read::<Vec<Area>>(&home["areas"]);
        read::<Vec<Floor>>(&home["floors"]);
        read::<User>(&snapshot["session"]["user"]);
        let plan: Floorplan = read(&home["floorplan"]);
        assert!(!devices.is_empty() && !entities.is_empty() && !states.is_empty());
        let placed: Vec<_> = plan
            .floors
            .values()
            .flat_map(|level| &level.devices)
            .collect();
        assert!(!placed.is_empty());
        for marker in placed {
            let id = marker.device.as_ref().expect("the plan places devices");
            assert!(devices.iter().any(|device| &device.id == id), "{id}");
        }
    }

    #[test]
    fn the_fake_runs_before_the_page() -> anyhow::Result<()> {
        let page = "<html><head><script type=\"module\">1</script></head></html>";
        let built = with_fake(page, "fake()")?;
        assert!(built.contains("<script>\nfake()</script>"));
        assert!(built.find("fake()") < built.find("module"));
        assert!(with_fake("<p>no head</p>", "fake()").is_err());
        assert!(with_fake(page, "'</script>'").is_err());
        Ok(())
    }

    #[test]
    fn questions_are_not_sent_in_the_clear() {
        assert!(relay_address(Some("http://relay.example/")).is_err());
        assert!(relay_address(Some("//relay.example/")).is_err());
        assert!(relay_address(Some("http://127.0.0.1:8571/")).is_ok());
        assert!(relay_address(Some("/demo/ask")).is_ok());
    }

    #[test]
    fn a_build_is_a_whole_site_without_the_compressed_copies() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let write = |path: &str, text: &str| -> anyhow::Result<()> {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a folder"))?;
            Ok(std::fs::write(path, text)?)
        };
        write("crates/irori/ui/index.html", "<head></head>")?;
        write("crates/irori/ui/app.js", "1")?;
        write("crates/irori/ui/app.js.br", "1")?;
        for script in SCRIPTS {
            write(script, "1\n")?;
        }
        write("demo/snapshot.json", "{}")?;
        write("examples/dashboards/at_a_glance/index.html", "<p>")?;
        write("examples/dashboards/at_a_glance/dashboard.toml", "")?;
        write("crates/irori/dashboards/irori.js", "1")?;
        write("crates/irori/dashboards/guide.md", "1")?;
        write("rules.wasm", "1")?;
        write("engine.wasm", "1")?;
        let programs = Programs {
            rules: root.path().join("rules.wasm"),
            engine: root.path().join("engine.wasm"),
        };
        write("extensions/demo/icon.svg", "<svg/>")?;
        write("extensions/protocols/zigbee/icon.svg", "<svg/>")?;
        write(
            "extensions/official.toml",
            "[[extension]]\nid = \"demo\"\nsource = \"extensions/demo\"\n\
             [[extension]]\nid = \"zigbee\"\nsource = \"extensions/protocols/zigbee\"\n",
        )?;
        let out = root.path().join("demo/dist");
        assert!(build(root.path(), &out, None, &programs).is_err());
        write("extensions/automations/app/dist/index.html", "<p>")?;
        build(root.path(), &out, Some("https://relay.example/"), &programs)?;
        let page = std::fs::read_to_string(out.join("index.html"))?;
        assert!(page.contains("const demoRelay = \"https://relay.example/\";"));
        build(root.path(), &out, None, &programs)?;
        let page = std::fs::read_to_string(out.join("index.html"))?;
        assert!(page.contains("const demoRelay = null;"));
        for file in [
            "index.html",
            "404.html",
            "_headers",
            "app.js",
            "demo/snapshot.json",
            "demo/rules.wasm",
            "demo/automations.wasm",
            "pages/automations/index.html",
            "demo/guide.md",
            "api/extensions/demo/icon.svg",
            "api/extensions/zigbee/icon.svg",
            "boards/at_a_glance/index.html",
            "irori/v1/irori.js",
        ] {
            assert!(out.join(file).is_file(), "{file}");
        }
        assert!(!out.join("app.js.br").exists());
        assert!(!out.join("boards/at_a_glance/dashboard.toml").exists());
        Ok(())
    }
}
