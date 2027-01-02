//! Dashboards (`docs/specs/dashboards.md`): web pages kept in `$CONFIG/dashboards/<id>/`, each
//! with a `dashboard.toml` saying what it may reach, and the API that reads, saves and restores
//! them.
//!
//! A dashboard's page is served like an extension's page (`server/apps.rs`): into the shell's
//! sandboxed frame, with no cookie and the same Content-Security-Policy. Its address carries a
//! key Irori makes for each dashboard when it starts, so the files are not open to anyone who
//! has not been given the dashboard. The shell checks every bridge message against the
//! dashboard's lists, which it takes from this server and never from the page.

use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Mutex, PoisonError};

use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use irori_types::dashboard::{self, DESCRIPTION, Dashboard};
use irori_types::{DashboardId, PackagePath, UserId};
use serde::{Deserialize, Serialize};

pub mod packaged;

use super::auth::Actor;
use super::trail::Trail;
use super::{AppState, refused};

/// The folder in the config directory that holds the dashboards.
pub const FOLDER: &str = "dashboards";
/// Where each dashboard's versions are kept, inside [`FOLDER`]. Hidden, so it is never taken for
/// a dashboard and never served.
const VERSIONS: &str = ".versions";
/// How many versions of one dashboard are kept.
const KEPT_VERSIONS: u32 = 50;
/// The most a saved dashboard's request may be: its files, written as JSON.
const MOST_BODY: usize = 4 * 1024 * 1024;

/// The keys in the dashboards' addresses, made when Irori starts, and the lock every write takes.
#[derive(Debug, Default)]
pub struct Boards {
    keys: Mutex<BTreeMap<DashboardId, String>>,
    /// The keys in the drafts' addresses: others than the dashboards', which are handed to
    /// everyone a dashboard is shared with. Only an owner is given these.
    draft_keys: Mutex<BTreeMap<DashboardId, String>>,
    writing: tokio::sync::Mutex<()>,
}

impl Boards {
    /// The key in `id`'s address, made the first time it is asked for.
    fn key_for(&self, id: &DashboardId) -> String {
        Self::key_in(&self.keys, id)
    }

    /// The key in the address of `id`'s draft.
    fn draft_key_for(&self, id: &DashboardId) -> String {
        Self::key_in(&self.draft_keys, id)
    }

    fn key_in(keys: &Mutex<BTreeMap<DashboardId, String>>, id: &DashboardId) -> String {
        let mut keys = keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.entry(id.clone())
            .or_insert_with(|| {
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes).expect("the OS must be able to hand over random bytes");
                super::auth::hex(&bytes)
            })
            .clone()
    }

    /// Lets go of `id`'s keys: the addresses handed out before open nothing any more, and the
    /// next ones asked for are new.
    fn forget(&self, id: &DashboardId) {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        self.forget_draft(id);
    }

    /// Lets go of the key in the address of `id`'s draft.
    fn forget_draft(&self, id: &DashboardId) {
        self.draft_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    /// A save changed who `id` is shared with. Anybody taken off may still hold its address,
    /// so it is replaced; the people left are handed the new one with the list.
    fn shared(&self, id: &DashboardId, before: Option<&[UserId]>, now: &[UserId]) {
        if before.is_some_and(|before| before.iter().any(|user| !now.contains(user))) {
            self.keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(id);
        }
    }

    /// The dashboard a key belongs to.
    fn id_for(&self, key: &str) -> Option<DashboardId> {
        Self::id_in(&self.keys, key)
    }

    /// The dashboard a draft's key belongs to.
    fn draft_id_for(&self, key: &str) -> Option<DashboardId> {
        Self::id_in(&self.draft_keys, key)
    }

    fn id_in(keys: &Mutex<BTreeMap<DashboardId, String>>, key: &str) -> Option<DashboardId> {
        keys.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(_, known)| known.as_str() == key)
            .map(|(id, _)| id.clone())
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dashboards", get(list).post(create))
        .route(
            "/api/dashboards/{id}",
            get(read)
                .put(save)
                .patch(rename)
                .delete(remove)
                .layer(axum::extract::DefaultBodyLimit::max(MOST_BODY)),
        )
        .route(
            "/api/dashboards/{id}/people",
            axum::routing::put(packaged::share),
        )
        .route("/api/dashboards/{id}/versions", get(versions))
        .route(
            "/api/dashboards/{id}/versions/{version}/restore",
            post(restore),
        )
        .route(
            "/api/dashboards/{id}/draft",
            get(read_draft).delete(discard_draft),
        )
        .route("/boards/{key}/", get(page_index))
        .route("/boards/{key}/{*path}", get(page_file))
        .route("/drafts/{key}/", get(draft_index))
        .route("/drafts/{key}/{*path}", get(draft_file))
        .route("/irori/v1/{file}", get(script))
}

// ---- What is on disk --------------------------------------------------------------------

/// One dashboard as it is kept: its description and its page's files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub dashboard: Dashboard,
    pub files: BTreeMap<String, String>,
}

/// One kept version.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Version {
    version: u32,
    saved_at: jiff::Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<UserId>,
    #[serde(flatten)]
    saved: Saved,
}

fn folder(config: &FsPath) -> PathBuf {
    config.join(FOLDER)
}

/// Every dashboard that can be read, by id. One whose description is broken is left out and
/// said in the log, so one mistake doesn't hide the rest.
pub fn all(config: &FsPath) -> Vec<(DashboardId, Dashboard)> {
    let Ok(entries) = std::fs::read_dir(folder(config)) else {
        return Vec::new();
    };
    let mut found: Vec<(DashboardId, Dashboard)> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            let id =
                DashboardId::try_from(entry.file_name().to_string_lossy().into_owned()).ok()?;
            match description(&entry.path()) {
                Ok(dashboard) => Some((id, dashboard)),
                Err(why) => {
                    tracing::warn!(dashboard = %id, "dashboard left out: {why}");
                    None
                }
            }
        })
        .collect();
    found.sort_by(|a, b| a.1.name.cmp(&b.1.name).then(a.0.cmp(&b.0)));
    found
}

fn description(dir: &FsPath) -> Result<Dashboard, String> {
    let text = std::fs::read_to_string(dir.join(DESCRIPTION))
        .map_err(|error| format!("{DESCRIPTION} could not be read: {error}"))?;
    let dashboard: Dashboard =
        toml::from_str(&text).map_err(|error| format!("{DESCRIPTION}: {error}"))?;
    dashboard
        .check()
        .map_err(|why| format!("{DESCRIPTION}: {why}"))?;
    Ok(dashboard)
}

/// One dashboard, whole. `None` when there is none by that id, or it can't be read.
pub fn one(config: &FsPath, id: &DashboardId) -> Option<Saved> {
    let dir = folder(config).join(id.as_str());
    let dashboard = description(&dir).ok()?;
    let mut files = BTreeMap::new();
    gather(&dir, &dir, &mut files).ok()?;
    files.remove(DESCRIPTION);
    Some(Saved { dashboard, files })
}

/// The page's text files under `dir`, by their path from `root`. Hidden names are left out, as
/// they are never served.
fn gather(
    root: &FsPath,
    dir: &FsPath,
    files: &mut BTreeMap<String, String>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            gather(root, &path, files)?;
        } else if let (Ok(relative), Ok(text)) =
            (path.strip_prefix(root), std::fs::read_to_string(&path))
        {
            let relative = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            files.insert(relative, text);
        }
    }
    Ok(())
}

/// The newest version kept, or 0 for a dashboard made by hand and never saved through Irori.
fn newest(config: &FsPath, id: &DashboardId) -> u32 {
    kept(config, id).last().copied().unwrap_or(0)
}

/// The versions kept, oldest first.
fn kept(config: &FsPath, id: &DashboardId) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(folder(config).join(VERSIONS).join(id.as_str())) else {
        return Vec::new();
    };
    let mut numbers: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_suffix(".json")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers
}

fn version_file(config: &FsPath, id: &DashboardId, version: u32) -> PathBuf {
    folder(config)
        .join(VERSIONS)
        .join(id.as_str())
        .join(format!("{version}.json"))
}

/// Writes `saved` as dashboard `id`, replacing all of what was there, and keeps it as a new
/// version. Saving what is already there changes nothing and answers the version it has.
pub fn write(
    config: &FsPath,
    id: &DashboardId,
    saved: &Saved,
    by: Option<&UserId>,
) -> Result<u32, String> {
    saved.dashboard.check()?;
    dashboard::check_files(&saved.files)?;
    let current = newest(config, id);
    if current > 0 && one(config, id).as_ref() == Some(saved) {
        return Ok(current);
    }
    let root = folder(config);
    let failed = |error: std::io::Error| format!("the dashboard could not be written: {error}");
    std::fs::create_dir_all(&root).map_err(failed)?;
    // Written beside it first, then swapped in, so a failure halfway leaves the old one whole.
    let staged = root.join(format!(".{id}.new"));
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged).map_err(failed)?;
    let description = toml::to_string_pretty(&saved.dashboard)
        .map_err(|error| format!("the description could not be written: {error}"))?;
    std::fs::write(staged.join(DESCRIPTION), description).map_err(failed)?;
    for (path, text) in &saved.files {
        let path = PackagePath::try_from(path.clone()).map_err(|why| why.to_string())?;
        let file = staged.join(path.as_str());
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        std::fs::write(file, text).map_err(failed)?;
    }
    let target = root.join(id.as_str());
    let old = root.join(format!(".{id}.old"));
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(&target, &old).map_err(failed)?;
    }
    std::fs::rename(&staged, &target).map_err(failed)?;
    let _ = std::fs::remove_dir_all(&old);

    let version = current + 1;
    let kept_file = version_file(config, id, version);
    if let Some(parent) = kept_file.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let record = Version {
        version,
        saved_at: jiff::Timestamp::now(),
        by: by.cloned(),
        saved: saved.clone(),
    };
    let text = serde_json::to_string(&record)
        .map_err(|error| format!("the version could not be written: {error}"))?;
    std::fs::write(kept_file, text).map_err(failed)?;
    for old in kept(config, id)
        .into_iter()
        .take_while(|old| *old + KEPT_VERSIONS <= version)
    {
        let _ = std::fs::remove_file(version_file(config, id, old));
    }
    Ok(version)
}

// ---- Drafts -----------------------------------------------------------------------------

/// Where the assistant's drafts are kept, in the data directory: one per dashboard, the latest,
/// until the owner saves it. A draft is not backed up.
pub(crate) const DRAFTS: &str = "dashboard-drafts";

fn draft_folder(data: &FsPath, id: &DashboardId) -> PathBuf {
    data.join(DRAFTS).join(id.as_str())
}

/// A draft as it is kept: what would be saved, and which draft of the dashboard it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Draft {
    n: u32,
    #[serde(flatten)]
    saved: Saved,
}

// Only the assistant drafts, so a build without it leaves this unused.
#[cfg_attr(not(feature = "assist"), allow(dead_code))]
/// Keeps `saved` as the draft of dashboard `id`, in place of the one before. Answers which draft
/// it is: one more than the last, so a page showing the last one knows to load this one.
pub fn save_draft(data: &FsPath, id: &DashboardId, saved: &Saved) -> Result<u32, String> {
    saved.dashboard.check()?;
    dashboard::check_files(&saved.files)?;
    let n = read_draft_file(data, id).map_or(1, |draft| draft.n + 1);
    write_draft(data, id, saved, n)?;
    Ok(n)
}

fn write_draft(data: &FsPath, id: &DashboardId, saved: &Saved, n: u32) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("the draft could not be written: {error}");
    // Written beside the draft shown now and put in its place once whole, so its page is not
    // missing while it is written.
    let shown = draft_folder(data, id);
    let dir = shown.with_extension("new");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(failed)?;
    for (path, text) in &saved.files {
        let path = PackagePath::try_from(path.clone()).map_err(|why| why.to_string())?;
        let file = dir.join("files").join(path.as_str());
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        std::fs::write(file, text).map_err(failed)?;
    }
    let record = Draft {
        n,
        saved: saved.clone(),
    };
    let text = serde_json::to_string(&record).map_err(|error| error.to_string())?;
    std::fs::write(dir.join("draft.json"), text).map_err(failed)?;
    let _ = std::fs::remove_dir_all(&shown);
    std::fs::rename(&dir, &shown).map_err(failed)?;
    Ok(())
}

/// What a dashboard is called before the assistant names it.
pub const UNNAMED: &str = "Dashboard";

/// A dashboard that has just been started and has nothing in it: draft 0, which the assistant's
/// first draft replaces.
fn blank() -> Saved {
    Saved {
        dashboard: Dashboard {
            name: UNNAMED.to_owned(),
            description: String::new(),
            icon: String::new(),
            bridge: dashboard::BRIDGE,
            theme: dashboard::Theme::Auto,
            entities: Vec::new(),
            control: Vec::new(),
            people: Vec::new(),
        },
        files: BTreeMap::from([(
            dashboard::ENTRY.to_owned(),
            "<!doctype html>\n<title>Dashboard</title>\n".to_owned(),
        )]),
    }
}

// Only the assistant drafts, so a build without it leaves this unused.
#[cfg_attr(not(feature = "assist"), allow(dead_code))]
/// Whether dashboard `id` has only just been started: nothing saved, and no draft yet but the
/// blank one.
pub fn is_blank(config: &FsPath, data: &FsPath, id: &DashboardId) -> bool {
    one(config, id).is_none() && read_draft_file(data, id).is_some_and(|draft| draft.n == 0)
}

// Only the assistant drafts, so a build without it leaves this unused.
#[cfg_attr(not(feature = "assist"), allow(dead_code))]
/// The draft of dashboard `id`, when the assistant has written one.
pub fn draft_of(data: &FsPath, id: &DashboardId) -> Option<Saved> {
    read_draft_file(data, id)
        .filter(|draft| draft.n > 0)
        .map(|draft| draft.saved)
}

fn read_draft_file(data: &FsPath, id: &DashboardId) -> Option<Draft> {
    let text = std::fs::read_to_string(draft_folder(data, id).join("draft.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn drop_draft(data: &FsPath, id: &DashboardId) {
    let _ = std::fs::remove_dir_all(draft_folder(data, id));
}

fn data_dir(state: &AppState) -> &FsPath {
    state.0.db.path.parent().unwrap_or(&state.0.db.path)
}

fn forget(config: &FsPath, id: &DashboardId) -> Result<bool, String> {
    let root = folder(config);
    let dir = root.join(id.as_str());
    if !dir.is_dir() {
        return Ok(false);
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|error| format!("the dashboard could not be removed: {error}"))?;
    let _ = std::fs::remove_dir_all(root.join(VERSIONS).join(id.as_str()));
    Ok(true)
}

fn version(config: &FsPath, id: &DashboardId, version: u32) -> Option<Version> {
    let text = std::fs::read_to_string(version_file(config, id, version)).ok()?;
    serde_json::from_str(&text).ok()
}

// ---- The API --------------------------------------------------------------------------

/// One dashboard in the list.
#[derive(Debug, Serialize)]
struct Entry {
    id: DashboardId,
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    icon: String,
    theme: dashboard::Theme,
    bridge: u32,
    entities: Vec<String>,
    control: Vec<String>,
    /// Who may open it besides the owner. Only an owner is told.
    people: Vec<UserId>,
    /// The newest version Irori kept: 0 for a draft that was never saved, and for a dashboard
    /// put in its folder by hand.
    version: u32,
    /// Whether it is in the dashboards folder, rather than only a draft of the assistant's.
    saved: bool,
    /// The extension it comes with. Such a dashboard is changed in the extension's settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    extension: Option<irori_types::ExtensionId>,
    /// That extension's settings, as far as its page may read them.
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<serde_json::Map<String, serde_json::Value>>,
    /// Where the shell frames its page.
    src: String,
    /// Which draft of it the assistant has waiting, if any. Only an owner is told.
    #[serde(skip_serializing_if = "Option::is_none")]
    draft: Option<u32>,
}

impl Entry {
    fn of(id: DashboardId, dashboard: Dashboard, version: u32, src: String, owner: bool) -> Self {
        Entry {
            name: dashboard.name,
            description: dashboard.description,
            icon: dashboard.icon,
            theme: dashboard.theme,
            bridge: dashboard.bridge,
            entities: dashboard.entities,
            control: dashboard.control,
            people: if owner { dashboard.people } else { Vec::new() },
            version,
            saved: true,
            extension: None,
            settings: None,
            src,
            draft: None,
            id,
        }
    }
}

/// The assistant's drafts, by dashboard.
fn drafts(data: &FsPath) -> Vec<(DashboardId, Draft)> {
    let Ok(entries) = std::fs::read_dir(data.join(DRAFTS)) else {
        return Vec::new();
    };
    let mut found: Vec<(DashboardId, Draft)> = entries
        .flatten()
        .filter_map(|entry| {
            let id =
                DashboardId::try_from(entry.file_name().to_string_lossy().into_owned()).ok()?;
            let draft = read_draft_file(data, &id)?;
            Some((id, draft))
        })
        .collect();
    found.sort_by(|a, b| a.1.saved.dashboard.name.cmp(&b.1.saved.dashboard.name));
    found
}

/// Whether `who` may open `dashboard` (`docs/specs/dashboards.md` §3).
fn may_open(who: &Actor, dashboard: &Dashboard) -> bool {
    who.owner
        || who.token.is_some()
        || who
            .user
            .as_ref()
            .is_some_and(|user| dashboard.open_to(&user.id))
}

async fn list(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
) -> Json<Vec<Entry>> {
    let config = state.0.config.dir().await;
    let boards = &state.0.dashboards;
    let mut listed: Vec<Entry> = all(&config)
        .into_iter()
        .filter(|(_, dashboard)| may_open(&who, dashboard))
        .map(|(id, dashboard)| {
            let src = format!("/boards/{}/", boards.key_for(&id));
            Entry::of(id.clone(), dashboard, newest(&config, &id), src, who.owner)
        })
        .collect();
    for packaged in packaged::all(&state.0.core, state.0.host.packages_dir(), &config) {
        if may_open(&who, &packaged.dashboard) {
            // Another address when the extension is updated or its settings change: a frame that
            // shows the page loads it again only when its address is another one.
            let src = format!(
                "/boards/{}/?v={:x}",
                boards.key_for(&packaged.id),
                packaged.edition()
            );
            let mut entry = Entry::of(packaged.id, packaged.dashboard, 0, src, who.owner);
            entry.extension = Some(packaged.extension);
            entry.settings = Some(packaged.settings);
            listed.push(entry);
        }
    }
    listed.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    // The owner also sees what the assistant drafted and nobody has saved yet: a draft of a
    // new dashboard would otherwise be lost from view once its chat is closed.
    if who.owner {
        for (id, draft) in drafts(data_dir(&state)) {
            match listed.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry.draft = Some(draft.n),
                None => {
                    let src = format!("/drafts/{}/", boards.draft_key_for(&id));
                    let mut entry = Entry::of(id, draft.saved.dashboard, 0, src, true);
                    entry.saved = false;
                    entry.draft = Some(draft.n);
                    listed.push(entry);
                }
            }
        }
    }
    Json(listed)
}

#[derive(Debug, Serialize)]
struct Whole {
    id: DashboardId,
    #[serde(flatten)]
    saved: Saved,
    version: u32,
}

fn no_such(id: &DashboardId) -> Response {
    refused(
        StatusCode::NOT_FOUND,
        format!("there is no dashboard `{id}`"),
    )
}

async fn read(State(state): State<AppState>, Path(id): Path<DashboardId>) -> Response {
    let config = state.0.config.dir().await;
    match one(&config, &id) {
        Some(saved) => Json(Whole {
            version: newest(&config, &id),
            saved,
            id,
        })
        .into_response(),
        None => {
            let packaged = packaged::one(&state.0.core, state.0.host.packages_dir(), &config, &id);
            match packaged.and_then(|packaged| packaged.whole()) {
                Some(saved) => Json(Whole {
                    version: 0,
                    saved,
                    id,
                })
                .into_response(),
                None => no_such(&id),
            }
        }
    }
}

#[derive(Debug, Serialize)]
struct SaveAnswer {
    version: u32,
    /// Patterns that match no entity the home has now.
    warnings: Vec<String>,
}

async fn save(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path(id): Path<DashboardId>,
    Json(saved): Json<Saved>,
) -> Response {
    trail.target(id.as_str());
    if let Some(refusal) = packaged::read_only(&state.0.core, &id) {
        return refusal;
    }
    let config = state.0.config.dir().await;
    let written = {
        let _writing = state.0.dashboards.writing.lock().await;
        let before = one(&config, &id).map(|saved| saved.dashboard.people);
        let written = write(&config, &id, &saved, who.user.as_ref().map(|user| &user.id));
        if written.is_ok() {
            state
                .0
                .dashboards
                .shared(&id, before.as_deref(), &saved.dashboard.people);
        }
        written
    };
    match written {
        Ok(version) => {
            // The draft has served once it is what was saved. Another save (a push from the
            // command line, say) leaves it for the owner to look at.
            let data = data_dir(&state);
            if read_draft_file(data, &id).is_some_and(|draft| draft.saved == saved) {
                drop_draft(data, &id);
            }
            let entities = state.0.core.entities();
            let ids: Vec<&str> = entities.iter().map(|entity| entity.id.as_str()).collect();
            let warnings = saved
                .dashboard
                .unmatched(&ids)
                .into_iter()
                .map(|pattern| format!("`{pattern}` matches no entity in the home now"))
                .collect();
            Json(SaveAnswer { version, warnings }).into_response()
        }
        Err(why) => refused(StatusCode::UNPROCESSABLE_ENTITY, why),
    }
}

async fn remove(
    State(state): State<AppState>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path(id): Path<DashboardId>,
) -> Response {
    trail.target(id.as_str());
    let config = state.0.config.dir().await;
    let removed = {
        let _writing = state.0.dashboards.writing.lock().await;
        forget(&config, &id)
    };
    // The home's own goes first, when a folder put there by hand has an extension's id.
    if matches!(removed, Ok(false))
        && let Some(refusal) = packaged::read_only(&state.0.core, &id)
    {
        return refusal;
    }
    if matches!(removed, Ok(true)) {
        drop_draft(data_dir(&state), &id);
        state.0.dashboards.forget(&id);
        // Its chat goes with it, so a dashboard given the same id later starts afresh, and an
        // answer under way stops rather than writing a draft of it again.
        #[cfg(feature = "assist")]
        {
            let scope = format!("dashboard:{id}");
            state.0.turns.stop(&scope);
            if let Err(why) = crate::assistant::clear_for_all(&state.0.db.path, &scope) {
                tracing::warn!(%id, %why, "the deleted dashboard's chat was not cleared");
            }
        }
    }
    match removed {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => no_such(&id),
        Err(why) => refused(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

#[derive(Debug, Serialize)]
struct VersionEntry {
    version: u32,
    saved_at: jiff::Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<UserId>,
}

async fn versions(State(state): State<AppState>, Path(id): Path<DashboardId>) -> Response {
    let config = state.0.config.dir().await;
    if one(&config, &id).is_none() {
        return no_such(&id);
    }
    let mut entries: Vec<VersionEntry> = kept(&config, &id)
        .into_iter()
        .filter_map(|number| version(&config, &id, number))
        .map(|kept| VersionEntry {
            version: kept.version,
            saved_at: kept.saved_at,
            by: kept.by,
        })
        .collect();
    entries.reverse();
    Json(entries).into_response()
}

async fn restore(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path((id, number)): Path<(DashboardId, u32)>,
) -> Response {
    trail.target(id.as_str());
    trail.detail(format!("version {number}"));
    if let Some(refusal) = packaged::read_only(&state.0.core, &id) {
        return refusal;
    }
    let config = state.0.config.dir().await;
    let Some(kept) = version(&config, &id, number) else {
        return refused(
            StatusCode::NOT_FOUND,
            format!("dashboard `{id}` has no version {number}"),
        );
    };
    let written = {
        let _writing = state.0.dashboards.writing.lock().await;
        let before = one(&config, &id).map(|saved| saved.dashboard.people);
        let written = write(
            &config,
            &id,
            &kept.saved,
            who.user.as_ref().map(|user| &user.id),
        );
        if written.is_ok() {
            state
                .0
                .dashboards
                .shared(&id, before.as_deref(), &kept.saved.dashboard.people);
        }
        written
    };
    match written {
        Ok(version) => Json(serde_json::json!({ "version": version })).into_response(),
        Err(why) => refused(StatusCode::UNPROCESSABLE_ENTITY, why),
    }
}

/// The assistant's draft of a dashboard, with the address it is shown at.
#[derive(Debug, Serialize)]
struct DraftAnswer {
    n: u32,
    #[serde(flatten)]
    saved: Saved,
    src: String,
}

async fn read_draft(State(state): State<AppState>, Path(id): Path<DashboardId>) -> Response {
    match read_draft_file(data_dir(&state), &id) {
        Some(draft) => Json(DraftAnswer {
            n: draft.n,
            saved: draft.saved,
            src: format!("/drafts/{}/", state.0.dashboards.draft_key_for(&id)),
        })
        .into_response(),
        None => refused(
            StatusCode::NOT_FOUND,
            format!("there is no draft of the dashboard `{id}`"),
        ),
    }
}

#[derive(Debug, Serialize)]
struct Created {
    id: DashboardId,
}

/// Starts a new dashboard, empty, for the assistant to write: its id, chosen here at random, and a blank
/// draft, so it has a place in the shell before anything is in it. Discarding the draft ends it.
async fn create(
    State(state): State<AppState>,
    axum::Extension(trail): axum::Extension<Trail>,
) -> Response {
    let config = state.0.config.dir().await;
    let data = data_dir(&state);
    let _writing = state.0.dashboards.writing.lock().await;
    let Some(id) = free_id(&config, data) else {
        return refused(
            StatusCode::CONFLICT,
            "there are too many dashboards".to_owned(),
        );
    };
    trail.target(id.as_str());
    // The id may have been a dashboard's that was discarded: its chat goes with it.
    #[cfg(feature = "assist")]
    if let Err(why) = crate::assistant::clear_for_all(&state.0.db.path, &format!("dashboard:{id}"))
    {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, why);
    }
    match write_draft(data, &id, &blank(), 0) {
        Ok(()) => (StatusCode::CREATED, Json(Created { id })).into_response(),
        Err(why) => refused(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

/// A new random id, ten letters and digits starting with a letter, that is neither saved nor
/// drafted. Random so an id is never handed out twice, with the chat of one that went before.
fn free_id(config: &FsPath, data: &FsPath) -> Option<DashboardId> {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    const ANY: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..16).find_map(|_| {
        let mut bytes = [0u8; 10];
        getrandom::fill(&mut bytes).ok()?;
        let id: String = bytes
            .iter()
            .enumerate()
            .map(|(n, byte)| {
                let from = if n == 0 { LETTERS } else { ANY };
                char::from(from[usize::from(*byte) % from.len()])
            })
            .collect();
        DashboardId::try_from(id)
            .ok()
            .filter(|id| one(config, id).is_none() && read_draft_file(data, id).is_none())
    })
}

#[derive(Debug, Deserialize)]
struct Renamed {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Debug, Serialize)]
struct RenameAnswer {
    /// The saved dashboard's new version, when there is a saved dashboard.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
}

/// A new name or icon, by hand: the saved dashboard takes it as a new version, and a draft
/// waiting to be saved takes it too, keeping its number, so Save does not undo it.
async fn rename(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path(id): Path<DashboardId>,
    Json(renamed): Json<Renamed>,
) -> Response {
    trail.target(id.as_str());
    if let Some(refusal) = packaged::read_only(&state.0.core, &id) {
        return refusal;
    }
    let config = state.0.config.dir().await;
    let data = data_dir(&state);
    let _writing = state.0.dashboards.writing.lock().await;
    let change = |saved: &mut Saved| {
        if let Some(name) = &renamed.name {
            saved.dashboard.name = name.trim().to_owned();
        }
        if let Some(icon) = &renamed.icon {
            saved.dashboard.icon = icon.trim().to_owned();
        }
        saved.dashboard.check()
    };
    let saved = one(&config, &id);
    let draft = read_draft_file(data, &id).filter(|draft| draft.n > 0);
    if saved.is_none() && draft.is_none() {
        return refused(
            StatusCode::NOT_FOUND,
            format!("there is no dashboard `{id}`"),
        );
    }
    let mut version = None;
    if let Some(mut saved) = saved {
        if let Err(why) = change(&mut saved) {
            return refused(StatusCode::UNPROCESSABLE_ENTITY, why);
        }
        match write(&config, &id, &saved, who.user.as_ref().map(|user| &user.id)) {
            Ok(n) => version = Some(n),
            Err(why) => return refused(StatusCode::UNPROCESSABLE_ENTITY, why),
        }
    }
    if let Some(mut draft) = draft {
        if let Err(why) = change(&mut draft.saved) {
            return refused(StatusCode::UNPROCESSABLE_ENTITY, why);
        }
        if let Err(why) = write_draft(data, &id, &draft.saved, draft.n) {
            return refused(StatusCode::INTERNAL_SERVER_ERROR, why);
        }
    }
    Json(RenameAnswer { version }).into_response()
}

/// Throws the assistant's draft away. The saved dashboard, if there is one, stays as it is.
async fn discard_draft(
    State(state): State<AppState>,
    axum::Extension(trail): axum::Extension<Trail>,
    Path(id): Path<DashboardId>,
) -> Response {
    trail.target(id.as_str());
    drop_draft(data_dir(&state), &id);
    state.0.dashboards.forget_draft(&id);
    StatusCode::NO_CONTENT.into_response()
}

// ---- The page and the script ------------------------------------------------------------

async fn page_index(
    state: State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    page(state, key, String::new(), &headers).await
}

async fn page_file(
    state: State<AppState>,
    Path((key, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    page(state, key, path, &headers).await
}

async fn draft_index(
    state: State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    page_of(state, key, String::new(), &headers, true).await
}

async fn draft_file(
    state: State<AppState>,
    Path((key, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    page_of(state, key, path, &headers, true).await
}

async fn page(state: State<AppState>, key: String, path: String, headers: &HeaderMap) -> Response {
    page_of(state, key, path, headers, false).await
}

/// One file of a dashboard's page, or of its draft's.
async fn page_of(
    State(state): State<AppState>,
    key: String,
    path: String,
    headers: &HeaderMap,
    draft: bool,
) -> Response {
    if super::apps::opened_on_its_own(headers) {
        return (
            StatusCode::FORBIDDEN,
            "This is part of a dashboard. Open it from IroriOS: /dashboards\n",
        )
            .into_response();
    }
    let gone = || refused(StatusCode::NOT_FOUND, "no such dashboard file".to_owned());
    let boards = &state.0.dashboards;
    let found = if draft {
        boards.draft_id_for(&key)
    } else {
        boards.id_for(&key)
    };
    let Some(id) = found else {
        return gone();
    };
    let relative = if path.is_empty() {
        dashboard::ENTRY.to_owned()
    } else {
        path
    };
    let Ok(relative) = PackagePath::try_from(relative) else {
        return gone();
    };
    if relative.as_str() == DESCRIPTION {
        return gone();
    }
    let file = if draft {
        draft_folder(data_dir(&state), &id)
            .join("files")
            .join(relative.as_str())
    } else {
        let config = state.0.config.dir().await;
        let own = folder(&config).join(id.as_str());
        let dir = if own.join(DESCRIPTION).exists() {
            own
        } else {
            let found = packaged::one(&state.0.core, state.0.host.packages_dir(), &config, &id);
            match found {
                Some(packaged) => packaged.folder,
                None => return gone(),
            }
        };
        dir.join(relative.as_str())
    };
    match std::fs::read(&file) {
        Ok(bytes) => {
            let mut response = bytes.into_response();
            let out = response.headers_mut();
            out.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(super::apps::content_type(&file)),
            );
            if let Ok(policy) = HeaderValue::from_str(&super::apps::page_csp(headers)) {
                out.insert(header::CONTENT_SECURITY_POLICY, policy);
            }
            out.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            out.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
        }
        Err(_) => gone(),
    }
}

/// `irori.js`, its type definitions, and the guide for authors.
pub const SCRIPT: &str = include_str!("../../dashboards/irori.js");
pub const TYPES: &str = include_str!("../../dashboards/irori.d.ts");
pub const GUIDE: &str = include_str!("../../dashboards/guide.md");

async fn script(Path(file): Path<String>) -> Response {
    let (body, kind) = match file.as_str() {
        "irori.js" => (SCRIPT, "text/javascript; charset=utf-8"),
        "irori.d.ts" => (TYPES, "text/plain; charset=utf-8"),
        "guide.md" => (GUIDE, "text/markdown; charset=utf-8"),
        _ => return refused(StatusCode::NOT_FOUND, format!("there is no `{file}`")),
    };
    let mut response = body.into_response();
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    // A dashboard's page has an origin of its own, so loading this module is a cross-origin
    // fetch.
    out.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(name: &str) -> Saved {
        Saved {
            dashboard: Dashboard {
                name: name.to_owned(),
                description: String::new(),
                icon: String::new(),
                bridge: dashboard::BRIDGE,
                theme: dashboard::Theme::Dark,
                entities: vec!["light.*".to_owned()],
                control: Vec::new(),
                people: Vec::new(),
            },
            files: BTreeMap::from([
                ("index.html".to_owned(), "<!doctype html>".to_owned()),
                ("js/app.js".to_owned(), "export {}".to_owned()),
            ]),
        }
    }

    fn id(text: &str) -> DashboardId {
        DashboardId::try_from(text.to_owned()).expect("an id")
    }

    #[test]
    fn a_new_dashboard_takes_the_first_free_id_and_starts_blank() -> anyhow::Result<()> {
        let config = tempfile::tempdir()?;
        let data = tempfile::tempdir()?;
        let first = free_id(config.path(), data.path()).expect("an id");
        assert_eq!(first.as_str().len(), 10);
        assert!(first.as_str().starts_with(|c: char| c.is_ascii_lowercase()));
        write_draft(data.path(), &first, &blank(), 0).map_err(anyhow::Error::msg)?;
        assert!(is_blank(config.path(), data.path(), &first));
        assert_eq!(
            draft_of(data.path(), &first),
            None,
            "a blank draft shows nothing"
        );
        let second = free_id(config.path(), data.path()).expect("an id");
        assert_ne!(second, first);

        // Once the assistant has drafted it, it is no longer blank.
        write_draft(data.path(), &first, &board("Hall"), 1).map_err(anyhow::Error::msg)?;
        assert!(!is_blank(config.path(), data.path(), &first));
        assert_eq!(draft_of(data.path(), &first), Some(board("Hall")));
        // Nor is one that was saved.
        write(config.path(), &second, &board("Porch"), None).map_err(anyhow::Error::msg)?;
        assert!(!is_blank(config.path(), data.path(), &second));
        Ok(())
    }

    #[test]
    fn a_save_is_read_back_whole_and_kept_as_a_version() -> anyhow::Result<()> {
        let config = tempfile::tempdir()?;
        let hall = id("hall");
        assert_eq!(write(config.path(), &hall, &board("Hall"), None), Ok(1));
        assert_eq!(one(config.path(), &hall), Some(board("Hall")));
        // The same again is no new version.
        assert_eq!(write(config.path(), &hall, &board("Hall"), None), Ok(1));
        assert_eq!(write(config.path(), &hall, &board("Hallway"), None), Ok(2));
        assert_eq!(kept(config.path(), &hall), vec![1, 2]);
        let first = version(config.path(), &hall, 1).expect("kept");
        assert_eq!(first.saved, board("Hall"));
        // A file that is no longer part of it is gone.
        let mut smaller = board("Hallway");
        smaller.files.remove("js/app.js");
        write(config.path(), &hall, &smaller, None).map_err(anyhow::Error::msg)?;
        assert!(!config.path().join("dashboards/hall/js/app.js").exists());
        assert_eq!(all(config.path()).len(), 1, "versions are not a dashboard");
        Ok(())
    }

    #[test]
    fn only_the_newest_versions_are_kept() -> anyhow::Result<()> {
        let config = tempfile::tempdir()?;
        let hall = id("hall");
        for n in 0..(KEPT_VERSIONS + 3) {
            write(config.path(), &hall, &board(&format!("Hall {n}")), None)
                .map_err(anyhow::Error::msg)?;
        }
        let kept = kept(config.path(), &hall);
        assert_eq!(kept.len(), KEPT_VERSIONS as usize);
        assert_eq!(kept.first(), Some(&4));
        Ok(())
    }

    #[test]
    fn a_broken_dashboard_is_refused_and_one_on_disk_is_left_out() -> anyhow::Result<()> {
        let config = tempfile::tempdir()?;
        let mut broken = board("Hall");
        broken.dashboard.entities = vec!["light".to_owned()];
        assert!(write(config.path(), &id("hall"), &broken, None).is_err());
        let mut no_page = board("Hall");
        no_page.files.remove("index.html");
        assert!(write(config.path(), &id("hall"), &no_page, None).is_err());

        write(config.path(), &id("good"), &board("Good"), None).map_err(anyhow::Error::msg)?;
        let bad = config.path().join("dashboards/bad");
        std::fs::create_dir_all(&bad)?;
        std::fs::write(bad.join("dashboard.toml"), "name = 3")?;
        let found: Vec<String> = all(config.path())
            .into_iter()
            .map(|(id, _)| id.to_string())
            .collect();
        assert_eq!(found, vec!["good"]);
        Ok(())
    }

    #[test]
    fn removing_takes_the_versions_with_it() -> anyhow::Result<()> {
        let config = tempfile::tempdir()?;
        let hall = id("hall");
        write(config.path(), &hall, &board("Hall"), None).map_err(anyhow::Error::msg)?;
        assert_eq!(forget(config.path(), &hall), Ok(true));
        assert!(one(config.path(), &hall).is_none());
        assert!(kept(config.path(), &hall).is_empty());
        assert_eq!(forget(config.path(), &hall), Ok(false));
        Ok(())
    }

    #[test]
    fn a_draft_replaces_the_last_and_counts_on() -> anyhow::Result<()> {
        let data = tempfile::tempdir()?;
        let hall = id("hall");
        assert_eq!(
            save_draft(data.path(), &hall, &board("Hall")).map_err(anyhow::Error::msg)?,
            1
        );
        assert_eq!(
            save_draft(data.path(), &hall, &board("Hall 2")).map_err(anyhow::Error::msg)?,
            2
        );
        let kept =
            read_draft_file(data.path(), &hall).ok_or_else(|| anyhow::anyhow!("no draft"))?;
        assert_eq!(kept.saved, board("Hall 2"));
        assert!(
            draft_folder(data.path(), &hall)
                .join("files/index.html")
                .exists()
        );
        drop_draft(data.path(), &hall);
        assert!(read_draft_file(data.path(), &hall).is_none());
        Ok(())
    }

    #[test]
    fn a_key_names_one_dashboard_until_somebody_loses_it() {
        let boards = Boards::default();
        let hall = id("hall");
        let key = boards.key_for(&hall);
        assert_eq!(key.len(), 32);
        assert_eq!(boards.key_for(&hall), key);
        assert_ne!(boards.key_for(&id("kitchen")), key);
        assert_eq!(boards.id_for(&key), Some(hall.clone()));
        assert_eq!(boards.id_for("guess"), None);
        // Somebody taken off the dashboard: its address changes. Somebody added: it does not.
        let (leo, mia) = (
            UserId::try_from("leo".to_owned()).expect("an id"),
            UserId::try_from("mia".to_owned()).expect("an id"),
        );
        boards.shared(
            &hall,
            Some(std::slice::from_ref(&leo)),
            &[leo.clone(), mia.clone()],
        );
        assert_eq!(boards.key_for(&hall), key);
        boards.shared(&hall, Some(&[leo.clone(), mia]), &[leo]);
        assert_eq!(boards.id_for(&key), None);
        let key = boards.key_for(&hall);
        assert_ne!(key, boards.key_for(&id("kitchen")));
        // A draft's key is another, so the dashboard's key does not open its draft.
        let draft = boards.draft_key_for(&hall);
        assert_ne!(draft, key);
        assert_eq!(boards.draft_id_for(&key), None);
        assert_eq!(boards.draft_id_for(&draft), Some(hall.clone()));
        // Deleted: neither opens anything, and the same id later gets new ones.
        boards.forget(&hall);
        assert_eq!(boards.id_for(&key), None);
        assert_eq!(boards.draft_id_for(&draft), None);
        assert_ne!(boards.key_for(&hall), key);
    }
}
