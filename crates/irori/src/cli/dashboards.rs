//! `irori dashboards`: push a folder written by hand or by an AI model, pull one back, and look
//! after its versions (`docs/specs/dashboards.md` §8).

use std::collections::BTreeMap;
use std::path::Path;

use irori_types::dashboard::{self, DESCRIPTION, Dashboard};
use serde_json::{Value, json};

use super::args::{DashboardsCmd, Remote};
use super::connect::{self, seg};
use super::output::{self, explain};
use super::prompt;

pub async fn run(remote: &Remote, cmd: DashboardsCmd) -> Result<(), String> {
    if let DashboardsCmd::Guide = cmd {
        print!("{}", crate::server::DASHBOARD_GUIDE);
        return Ok(());
    }
    let link = connect::connect(remote)?;
    let client = &link.client;
    match cmd {
        DashboardsCmd::Guide => Ok(()),
        DashboardsCmd::List => {
            let value: Value = client
                .get("/api/dashboards")
                .await
                .map_err(|e| explain(&e))?;
            output::show(link.json, &value, || {
                let list = value.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("no dashboards");
                }
                for board in list {
                    println!(
                        "{}\t{}\tversion {}\t/d/{}",
                        board["id"].as_str().unwrap_or_default(),
                        board["name"].as_str().unwrap_or_default(),
                        board["version"],
                        board["id"].as_str().unwrap_or_default(),
                    );
                }
            })
        }
        DashboardsCmd::Push { dir, id } => {
            let id = match id {
                Some(id) => id,
                None => dir
                    .canonicalize()
                    .ok()
                    .and_then(|dir| {
                        dir.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
                    .ok_or_else(|| "name the dashboard with --id".to_owned())?,
            };
            irori_types::DashboardId::try_from(id.clone()).map_err(|why| {
                format!("`{id}` can't be a dashboard's id ({why}); choose one with --id")
            })?;
            let (description, files) = read_folder(&dir)?;
            let value: Value = client
                .put(
                    &format!("/api/dashboards/{}", seg(&id)?),
                    &json!({ "dashboard": description, "files": files }),
                )
                .await
                .map_err(|e| explain(&e))?;
            output::show(link.json, &value, || {
                println!("saved {id}, version {}: /d/{id}", value["version"]);
                for warning in value["warnings"].as_array().into_iter().flatten() {
                    println!("warning: {}", warning.as_str().unwrap_or_default());
                }
            })
        }
        DashboardsCmd::Pull { id, dir } => {
            let value: Value = client
                .get(&format!("/api/dashboards/{}", seg(&id)?))
                .await
                .map_err(|e| explain(&e))?;
            write_folder(&dir, &value)?;
            output::done(
                link.json,
                &format!(
                    "wrote {id}, version {}, to {}",
                    value["version"],
                    dir.display()
                ),
            )
        }
        DashboardsCmd::Versions { id } => {
            let value: Value = client
                .get(&format!("/api/dashboards/{}/versions", seg(&id)?))
                .await
                .map_err(|e| explain(&e))?;
            output::show(link.json, &value, || {
                for kept in value.as_array().into_iter().flatten() {
                    println!(
                        "{}\t{}\t{}",
                        kept["version"],
                        kept["saved_at"].as_str().unwrap_or_default(),
                        kept["by"].as_str().unwrap_or_default()
                    );
                }
            })
        }
        DashboardsCmd::Restore { id, version } => {
            if !prompt::confirm(
                &format!("Save version {version} of {id} again as its newest?"),
                link.yes,
                link.json,
            )? {
                return output::done(link.json, "left the dashboard");
            }
            let value: Value = client
                .post(
                    &format!("/api/dashboards/{}/versions/{version}/restore", seg(&id)?),
                    &json!({}),
                )
                .await
                .map_err(|e| explain(&e))?;
            output::show(link.json, &value, || {
                println!("restored {id} as version {}", value["version"]);
            })
        }
        DashboardsCmd::Remove { id } => {
            if !prompt::confirm(
                &format!("Delete the dashboard {id} and all of its versions?"),
                link.yes,
                link.json,
            )? {
                return output::done(link.json, "left the dashboard");
            }
            client
                .empty(
                    reqwest::Method::DELETE,
                    &format!("/api/dashboards/{}", seg(&id)?),
                    None::<&()>,
                )
                .await
                .map_err(|e| explain(&e))?;
            output::done(link.json, &format!("deleted {id}"))
        }
    }
}

/// A dashboard's folder: its description, and its page's text files by path. Checked here first,
/// so a mistake is named before anything is sent.
fn read_folder(dir: &Path) -> Result<(Dashboard, BTreeMap<String, String>), String> {
    let text = std::fs::read_to_string(dir.join(DESCRIPTION)).map_err(|error| {
        format!(
            "could not read {}: {error}",
            dir.join(DESCRIPTION).display()
        )
    })?;
    let description: Dashboard =
        toml::from_str(&text).map_err(|error| format!("{DESCRIPTION}: {error}"))?;
    description
        .check()
        .map_err(|why| format!("{DESCRIPTION}: {why}"))?;
    let mut files = BTreeMap::new();
    gather(dir, dir, &mut files)?;
    files.remove(DESCRIPTION);
    dashboard::check_files(&files)?;
    Ok((description, files))
}

fn gather(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("could not read {}: {error}", dir.display()))?;
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if kind.is_symlink() {
            return Err(format!(
                "{} is a link. A dashboard holds plain files: copy the file in instead",
                path.display()
            ));
        }
        if kind.is_dir() {
            gather(root, &path, files)?;
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|_| {
            format!(
                "{} is not a text file. A dashboard holds text only: put a picture in as SVG \
                 or as a data: URL",
                path.display()
            )
        })?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("{} is outside the folder", path.display()))?
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        files.insert(relative, text);
    }
    Ok(())
}

fn write_folder(dir: &Path, value: &Value) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("could not write to {}: {error}", dir.display());
    let description: Dashboard = serde_json::from_value(value["dashboard"].clone())
        .map_err(|error| format!("the dashboard did not come back: {error}"))?;
    std::fs::create_dir_all(dir).map_err(failed)?;
    let text = toml::to_string_pretty(&description).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(DESCRIPTION), text).map_err(failed)?;
    for (path, text) in value["files"].as_object().into_iter().flatten() {
        let path =
            irori_types::PackagePath::try_from(path.clone()).map_err(|why| why.to_string())?;
        let file = dir.join(path.as_str());
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        std::fs::write(file, text.as_str().unwrap_or_default()).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_read_as_its_description_and_its_page() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("dashboard.toml"),
            "name = \"Hall\"\nbridge = 1\nentities = [\"light.*\"]\n",
        )?;
        std::fs::write(dir.path().join("index.html"), "<!doctype html>")?;
        std::fs::create_dir_all(dir.path().join("js"))?;
        std::fs::write(dir.path().join("js/app.js"), "export {}")?;
        std::fs::write(dir.path().join(".DS_Store"), "x")?;
        let (description, files) = read_folder(dir.path()).map_err(anyhow::Error::msg)?;
        assert_eq!(description.name, "Hall");
        assert_eq!(
            files.keys().cloned().collect::<Vec<_>>(),
            vec!["index.html".to_owned(), "js/app.js".to_owned()]
        );

        // Written out and read back, it is the same.
        let out = tempfile::tempdir()?;
        write_folder(
            out.path(),
            &json!({ "dashboard": description, "files": files }),
        )
        .map_err(anyhow::Error::msg)?;
        let again = read_folder(out.path()).map_err(anyhow::Error::msg)?;
        assert_eq!(again, (description, files));
        Ok(())
    }

    #[test]
    fn a_folder_with_a_mistake_says_which() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("dashboard.toml"),
            "name = \"Hall\"\nbridge = 1\n",
        )?;
        assert!(
            read_folder(dir.path())
                .expect_err("refused")
                .contains("index.html")
        );
        std::fs::write(dir.path().join("index.html"), "<!doctype html>")?;
        std::fs::write(
            dir.path().join("photo.jpg"),
            [0xffu8, 0xd8, 0xff, 0xe0, 0x00],
        )?;
        assert!(
            read_folder(dir.path())
                .expect_err("refused")
                .contains("not a text file")
        );
        Ok(())
    }
}
