//! Dashboards that extensions bring (`docs/specs/dashboards.md` §10). They are listed with the
//! home's own, under the extension's id, and read from its package: nothing here writes them. What
//! Irori keeps about one is who may open it, in the config folder, so that an update of the
//! extension doesn't lose it.

use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_core::{Core, ExtensionHost, ExtensionStatus};
use irori_types::dashboard::{self, DESCRIPTION, Dashboard};
use irori_types::{DashboardId, EntityId, ExtensionId, ExtensionManifest, UserId, Version};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Saved, description, folder, gather, no_such};
use crate::server::trail::Trail;
use crate::server::{AppState, is_write_only, refused};

/// Who may open each extension's dashboard, by its id. Beside the dashboards' folders.
const PEOPLE: &str = "people.toml";
/// A setting whose schema says this is given to the extension's dashboard.
const FOR_DASHBOARD: &str = "x-irori-dashboard";
/// How deep a settings schema is followed. Past it, a setting is taken to hold a secret.
const DEEPEST: usize = 16;

/// A dashboard an extension brings, as the home shows it.
#[derive(Debug, Clone)]
pub struct Packaged {
    pub id: DashboardId,
    pub extension: ExtensionId,
    pub version: Version,
    /// With the people the owner chose, and the entities chosen in the extension's settings.
    pub dashboard: Dashboard,
    /// The settings its page may read.
    pub settings: Map<String, Value>,
    pub folder: PathBuf,
}

/// The one id names both: the formats are the same.
fn dashboard_id(extension: &ExtensionId) -> Option<DashboardId> {
    DashboardId::try_from(extension.as_str()).ok()
}

/// Whether an extension that is installed brings a dashboard with this id, turned on or not.
pub fn has(core: &Core, id: &DashboardId) -> bool {
    core.extensions().iter().any(|(extension, overview)| {
        extension.as_str() == id.as_str()
            && overview
                .info
                .as_ref()
                .is_some_and(|info| info.dashboard.is_some())
    })
}

/// Every dashboard from an extension that is turned on. One with the id of a dashboard of the
/// home's own, or that can't be read, is left out and said in the log.
pub fn all(core: &Core, packages: &FsPath, config: &FsPath) -> Vec<Packaged> {
    let people = people(config);
    let mut found: Vec<Packaged> = core
        .extensions()
        .into_iter()
        .filter(|(_, overview)| overview.status != ExtensionStatus::Disabled)
        .filter_map(|(extension, overview)| {
            let info = overview.info?;
            let path = info.dashboard?;
            let id = dashboard_id(&extension)?;
            if folder(config).join(id.as_str()).join(DESCRIPTION).exists() {
                tracing::warn!(%extension, "its dashboard is left out: the home has one named `{id}`");
                return None;
            }
            let folder = packages.join(extension.as_str()).join(path.as_str());
            let mut dashboard = match description(&folder) {
                Ok(dashboard) => dashboard,
                Err(why) => {
                    tracing::warn!(%extension, "its dashboard is left out: {why}");
                    return None;
                }
            };
            dashboard.people = people.get(id.as_str()).cloned().unwrap_or_default();
            let (settings, entities) = info
                .config_schema
                .as_ref()
                .map(|schema| for_page(schema, &core.extension_settings_of(&extension)))
                .unwrap_or_default();
            for entity in entities {
                if !dashboard.entities.contains(&entity) {
                    dashboard.entities.push(entity);
                }
            }
            Some(Packaged {
                id,
                extension,
                version: info.version,
                dashboard,
                settings,
                folder,
            })
        })
        .collect();
    found.sort_by(|a, b| {
        a.dashboard
            .name
            .cmp(&b.dashboard.name)
            .then(a.id.cmp(&b.id))
    });
    found
}

pub fn one(core: &Core, packages: &FsPath, config: &FsPath, id: &DashboardId) -> Option<Packaged> {
    all(core, packages, config)
        .into_iter()
        .find(|packaged| packaged.id == *id)
}

impl Packaged {
    /// A number that is another one after an update of the extension or a change of what its page
    /// reads of its settings.
    pub fn edition(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash as _, Hasher as _};
        let mut hasher = DefaultHasher::new();
        self.version.to_string().hash(&mut hasher);
        Value::Object(self.settings.clone())
            .to_string()
            .hash(&mut hasher);
        hasher.finish()
    }

    /// Its description and its page's files, to read.
    pub fn whole(&self) -> Option<Saved> {
        let mut files = BTreeMap::new();
        gather(&self.folder, &self.folder, &mut files).ok()?;
        files.remove(DESCRIPTION);
        Some(Saved {
            dashboard: self.dashboard.clone(),
            files,
        })
    }
}

/// The settings a page may read, and the entities chosen in them. A setting is given only when its
/// schema says so, and never one that holds a secret, whatever its schema says. One that isn't set
/// has its default.
fn for_page(schema: &Value, settings: &Value) -> (Map<String, Value>, Vec<String>) {
    let mut given = Map::new();
    let mut entities = Vec::new();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return (given, entities);
    };
    for (key, field) in properties {
        if field.get(FOR_DASHBOARD) != Some(&Value::Bool(true)) || holds_secret(field, schema, 0) {
            continue;
        }
        let Some(value) = settings
            .get(key)
            .filter(|value| !value.is_null())
            .or_else(|| field.get("default"))
        else {
            continue;
        };
        chosen(field, schema, value, 0, &mut entities);
        given.insert(key.clone(), value.clone());
    }
    (given, entities)
}

/// The schema a `$ref` names, or the schema itself.
fn resolved<'a>(field: &'a Value, root: &'a Value) -> &'a Value {
    field
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .and_then(|name| root.get("$defs")?.get(name))
        .unwrap_or(field)
}

fn holds_secret(field: &Value, root: &Value, depth: usize) -> bool {
    if depth > DEEPEST || is_write_only(field, root) {
        return true;
    }
    let deeper = |field: &Value| holds_secret(field, root, depth + 1);
    let field = resolved(field, root);
    let named = |key: &str| {
        field
            .get(key)
            .and_then(Value::as_object)
            .is_some_and(|fields| fields.values().any(deeper))
    };
    let listed = |key: &str| {
        field
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|branches| branches.iter().any(deeper))
    };
    named("properties")
        || ["items", "additionalProperties"].iter().any(|key| {
            field
                .get(key)
                .is_some_and(|inner| inner.is_object() && deeper(inner))
        })
        || ["anyOf", "oneOf", "allOf"].iter().any(|key| listed(key))
}

/// Adds the entity ids in `value` that `field` says are entities.
fn chosen(field: &Value, root: &Value, value: &Value, depth: usize, into: &mut Vec<String>) {
    if depth > DEEPEST {
        return;
    }
    let field = resolved(field, root);
    match value {
        Value::String(text) => {
            // Only an entity id: a pattern typed into the settings file would reach more than the
            // owner was shown.
            if field.get("format").and_then(Value::as_str) == Some("entity")
                && EntityId::try_from(text.clone()).is_ok()
                && !into.contains(text)
            {
                into.push(text.clone());
            }
        }
        Value::Array(values) => {
            if let Some(items) = field.get("items") {
                for value in values {
                    chosen(items, root, value, depth + 1, into);
                }
            }
        }
        Value::Object(values) => {
            if let Some(fields) = field.get("properties").and_then(Value::as_object) {
                for (key, value) in values {
                    if let Some(field) = fields.get(key) {
                        chosen(field, root, value, depth + 1, into);
                    }
                }
            }
        }
        _ => {}
    }
}

// ---- Before one is installed ------------------------------------------------------------

/// Has the host refuse a package whose dashboard can't be shown, before it replaces or starts
/// anything.
pub fn check_packages(host: &ExtensionHost, config: PathBuf) {
    host.check_packages(move |dir, manifest| fits(&config, dir, manifest));
}

fn fits(config: &FsPath, package: &FsPath, manifest: &ExtensionManifest) -> Result<(), String> {
    let Some(contribution) = manifest.dashboard() else {
        return Ok(());
    };
    let id = &manifest.extension.id;
    if folder(config).join(id.as_str()).exists() {
        return Err(format!(
            "`{id}` brings a dashboard, and the home already has a dashboard with the ID `{id}`. \
             Delete that dashboard first, or save it under another ID."
        ));
    }
    check_folder(&package.join(contribution.path.as_str()))
        .map_err(|why| format!("`{id}`'s dashboard can't be used: {why}"))
}

/// Whether the folder of a package holds a dashboard.
pub fn check_folder(dir: &FsPath) -> Result<(), String> {
    let dashboard = description(dir)?;
    if !dashboard.people.is_empty() {
        return Err(format!(
            "{DESCRIPTION} names `people`: who may open it is for the owner of the home to say"
        ));
    }
    let mut files = BTreeMap::new();
    gather(dir, dir, &mut files).map_err(|error| error.to_string())?;
    files.remove(DESCRIPTION);
    dashboard::check_files(&files)
}

// ---- Who may open one -------------------------------------------------------------------

fn people(config: &FsPath) -> BTreeMap<String, Vec<UserId>> {
    let file = folder(config).join(PEOPLE);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return BTreeMap::new();
    };
    toml::from_str(&text).unwrap_or_else(|error| {
        tracing::warn!(file = %file.display(), "no one is let in by it: {error}");
        BTreeMap::new()
    })
}

fn write_people(config: &FsPath, all: &BTreeMap<String, Vec<UserId>>) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("the change could not be saved: {error}");
    let root = folder(config);
    std::fs::create_dir_all(&root).map_err(failed)?;
    let text = toml::to_string_pretty(all).map_err(|error| error.to_string())?;
    let staged = root.join(format!(".{PEOPLE}.new"));
    std::fs::write(&staged, text).map_err(failed)?;
    std::fs::rename(staged, root.join(PEOPLE)).map_err(failed)
}

/// Lets go of who may open an uninstalled extension's dashboard. What is installed under the same
/// id later may come from somebody else.
pub async fn uninstalled(state: &AppState, extension: &ExtensionId) {
    let Some(id) = dashboard_id(extension) else {
        return;
    };
    let config = state.0.config.dir().await;
    let _writing = state.0.dashboards.writing.lock().await;
    let mut all = people(&config);
    if all.remove(id.as_str()).is_some()
        && let Err(why) = write_people(&config, &all)
    {
        tracing::warn!(%extension, "who could open its dashboard is still in {PEOPLE}: {why}");
    }
    // A dashboard of the home's own keeps its address.
    if !folder(&config).join(id.as_str()).exists() {
        state.0.dashboards.forget(&id);
    }
}

/// Takes somebody who left the home off every extension's dashboard.
pub async fn person_left(state: &AppState, person: &UserId) {
    let config = state.0.config.dir().await;
    let _writing = state.0.dashboards.writing.lock().await;
    let mut all = people(&config);
    let mut changed = false;
    for (id, people) in &mut all {
        let before = people.clone();
        people.retain(|kept| kept != person);
        if *people != before {
            changed = true;
            if let Ok(id) = DashboardId::try_from(id.clone()) {
                state.0.dashboards.shared(&id, Some(&before), people);
            }
        }
    }
    if changed && let Err(why) = write_people(&config, &all) {
        tracing::warn!(user = %person, "still in {PEOPLE}: {why}");
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sharing {
    people: Vec<UserId>,
}

/// Says who may open an extension's dashboard. A dashboard of the home's own has its people in its
/// own description.
pub async fn share(
    State(state): State<AppState>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path(id): Path<DashboardId>,
    Json(sharing): Json<Sharing>,
) -> Response {
    trail.target(id.as_str());
    let config = state.0.config.dir().await;
    let _writing = state.0.dashboards.writing.lock().await;
    let Some(packaged) = one(&state.0.core, state.0.host.packages_dir(), &config, &id) else {
        if super::one(&config, &id).is_some() {
            return refused(
                StatusCode::CONFLICT,
                format!(
                    "`{id}` is the home's own dashboard: who may open it is in its \
                     {DESCRIPTION}. Save it with the change."
                ),
            );
        }
        return no_such(&id);
    };
    let mut all = people(&config);
    if sharing.people.is_empty() {
        all.remove(id.as_str());
    } else {
        all.insert(id.to_string(), sharing.people.clone());
    }
    if let Err(why) = write_people(&config, &all) {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, why);
    }
    state
        .0
        .dashboards
        .shared(&id, Some(&packaged.dashboard.people), &sharing.people);
    StatusCode::NO_CONTENT.into_response()
}

/// The refusal to change an extension's dashboard, if `id` is one's.
pub fn read_only(core: &Core, id: &DashboardId) -> Option<Response> {
    has(core, id).then(|| {
        refused(
            StatusCode::CONFLICT,
            format!(
                "`{id}` comes with an extension, so it can't be changed in Irori. To change what \
                 it shows, change the extension's settings."
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_page_is_given_marked_settings_and_never_a_secret() {
        let schema = json!({
            "$defs": {
                "Key": {"type": "string", "writeOnly": true},
                "Loop": {"type": "object", "properties": {"again": {"$ref": "#/$defs/Loop"}}},
            },
            "properties": {
                "solar": {"type": "string", "format": "entity", "x-irori-dashboard": true},
                "meters": {
                    "type": "array", "x-irori-dashboard": true,
                    "items": {"type": "object", "properties": {
                        "name": {"type": "string"},
                        "entity": {"type": "string", "format": "entity"},
                    }},
                },
                "currency": {"type": "string", "default": "JPY", "x-irori-dashboard": true},
                "account": {"type": "string"},
                "unmarked": {"type": "string", "format": "entity"},
                "key": {"$ref": "#/$defs/Key", "x-irori-dashboard": true},
                "nested": {
                    "type": "array", "x-irori-dashboard": true,
                    "items": {"type": "object", "properties": {"key": {"$ref": "#/$defs/Key"}}},
                },
                "loop": {"$ref": "#/$defs/Loop", "x-irori-dashboard": true},
            },
        });
        let (given, entities) = for_page(
            &schema,
            &json!({
                "solar": "sensor.roof",
                "meters": [{"name": "sensor.not_this", "entity": "sensor.fridge"}, {"entity": "sensor.*"}],
                "account": "someone", "unmarked": "sensor.other", "key": "hidden",
                "nested": [{"key": "hidden"}], "loop": {},
            }),
        );
        let keys: Vec<&str> = given.keys().map(String::as_str).collect();
        assert_eq!(keys, ["currency", "meters", "solar"]);
        assert_eq!(given["currency"], "JPY");
        assert_eq!(entities, ["sensor.fridge", "sensor.roof"]);
    }

    #[test]
    fn a_packages_dashboard_is_checked() -> anyhow::Result<()> {
        let package = tempfile::tempdir()?;
        let config = tempfile::tempdir()?;
        let manifest: ExtensionManifest = toml::from_str(
            "[extension]\nid = \"energy\"\nname = \"Energy\"\nversion = \"0.1.0\"\n\
             irori = \">=0.0.0\"\n[[contributes.dashboard]]\npath = \"dashboard\"\n",
        )?;
        let fits = || fits(config.path(), package.path(), &manifest);
        assert!(fits().is_err(), "no folder");
        let dir = package.path().join("dashboard");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("dashboard.toml"),
            "name = \"Energy\"\nbridge = 1\n",
        )?;
        assert!(fits().expect_err("no page").contains("index.html"));
        std::fs::write(dir.join("index.html"), "<!doctype html>")?;
        assert_eq!(fits(), Ok(()));
        std::fs::write(
            dir.join("dashboard.toml"),
            "name = \"Energy\"\nbridge = 1\npeople = [\"leo\"]\n",
        )?;
        assert!(fits().expect_err("people").contains("owner"));
        std::fs::write(
            dir.join("dashboard.toml"),
            "name = \"Energy\"\nbridge = 1\n",
        )?;
        std::fs::create_dir_all(config.path().join("dashboards/energy"))?;
        assert!(fits().expect_err("taken").contains("already has"));
        Ok(())
    }
}
