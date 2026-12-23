//! Builds "Try Irori" (`demo/`): the real web UI with a server faked in the browser, as a folder
//! any static file host can serve from its root.

use std::path::Path;

use anyhow::{Context as _, bail};

/// Where it goes. Build output, so not in the repository.
const OUT: &str = "demo/dist";

/// The home's dashboard, one of `examples/dashboards`. `demo/record.mjs` names it too.
const DASHBOARD: &str = "at_a_glance";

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
    build(&root, &out)?;
    println!(
        "demo built in {}\nIt has to be served from the root of its address. To try it here:\n\n    \
         node demo/serve.mjs\n\n\
         then open http://127.0.0.1:8570/",
        out.display()
    );
    Ok(())
}

fn build(root: &Path, out: &Path) -> anyhow::Result<()> {
    let ui = root.join("crates/irori/ui");
    let index = std::fs::read_to_string(ui.join("index.html"))
        .context("the UI isn't built: run `cargo xtask ui` first")?;
    let fake = ["demo/history.js", "demo/fake.js"]
        .map(|file| std::fs::read_to_string(root.join(file)))
        .into_iter()
        .collect::<Result<String, _>>()?;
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
    std::fs::copy(
        root.join("demo/snapshot.json"),
        out.join("demo/snapshot.json"),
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

    use super::{build, with_fake};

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
        write("demo/history.js", "1")?;
        write("demo/fake.js", "1")?;
        write("demo/snapshot.json", "{}")?;
        write("examples/dashboards/at_a_glance/index.html", "<p>")?;
        write("examples/dashboards/at_a_glance/dashboard.toml", "")?;
        write("crates/irori/dashboards/irori.js", "1")?;
        write("extensions/demo/icon.svg", "<svg/>")?;
        write("extensions/protocols/zigbee/icon.svg", "<svg/>")?;
        write(
            "extensions/official.toml",
            "[[extension]]\nid = \"demo\"\nsource = \"extensions/demo\"\n\
             [[extension]]\nid = \"zigbee\"\nsource = \"extensions/protocols/zigbee\"\n",
        )?;
        let out = root.path().join("demo/dist");
        build(root.path(), &out)?;
        for file in [
            "index.html",
            "404.html",
            "app.js",
            "demo/snapshot.json",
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
