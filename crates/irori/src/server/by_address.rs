//! Installing an extension by the address of its package (`docs/specs/extensions.md` §3).
//!
//! Nothing is known about such a package until it has been downloaded, so there are two steps:
//! `inspect` downloads it and answers with what its manifest says, and `install` installs it.
//! `inspect` answers with the package's SHA-256 too, and keeps the package for a while: an
//! `install` with that SHA-256 gets the very one the person was shown. An address may build its
//! archive anew for each request, or answer only once, so a second download could be neither.
//! Without the kept one, `install` downloads, and refuses a package with another SHA-256.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_types::{ExtensionManifest, Permissions};
use serde::{Deserialize, Serialize};

use super::{AppState, Approved, refused, refused_underway, unapproved_full_access};
use crate::packages::{self, Origin};

#[derive(Debug, Deserialize)]
pub(super) struct Inspect {
    url: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct Install {
    url: String,
    /// Same acknowledgement as an official install, and for one that makes Irori reachable from
    /// the internet as well. A tarball's manifest isn't known until it
    /// has been downloaded, so this is checked after that, against the manifest itself.
    #[serde(default)]
    approve_full_access: bool,
    /// The package `inspect` described. One that has changed since is refused.
    #[serde(default)]
    sha256: Option<String>,
}

/// What a package says about itself, for a person to read before it's installed.
#[derive(Debug, Serialize)]
struct Inspected {
    id: irori_types::ExtensionId,
    name: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// The name of the official extension whose id this package has. It isn't known to be that
    /// one: any package can use the id.
    #[serde(skip_serializing_if = "Option::is_none")]
    official_name: Option<String>,
    #[serde(flatten)]
    origin: Origin,
    /// Whether `permissions` amount to full access to this machine.
    full_access: bool,
    /// Everything it asks for, as in its manifest.
    permissions: Permissions,
    /// It takes messages from outside with nobody signed in (`/api/webhooks/<id>/…`).
    webhook: bool,
    /// The file it publishes at `/.well-known/appspecific/<name>`, by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    public_file: Option<String>,
    sha256: String,
}

impl Inspected {
    fn new(manifest: &ExtensionManifest, sha256: String) -> Self {
        let info = &manifest.extension;
        Self {
            id: info.id.clone(),
            name: info.name.to_string(),
            version: info.version.to_string(),
            description: info.description.as_ref().map(ToString::to_string),
            official_name: packages::official_by_id(&info.id).map(|item| item.name.to_string()),
            origin: info.into(),
            full_access: manifest.permissions.full_access(),
            permissions: manifest.permissions.clone(),
            webhook: manifest
                .contributes
                .protocol
                .iter()
                .any(|protocol| protocol.webhook),
            public_file: manifest
                .contributes
                .protocol
                .iter()
                .find_map(|protocol| protocol.public_file.clone()),
            sha256,
        }
    }
}

/// How long a package somebody was shown is kept for their yes.
const KEPT: Duration = Duration::from_secs(15 * 60);

/// The package last shown, unpacked in a folder of its own. One is enough: when two people look
/// at the same time, the first one's is downloaded again. Irori's next start deletes one that
/// was still here.
#[derive(Debug, Clone, Default)]
pub(super) struct Shown(Arc<Mutex<Option<Package>>>);

#[derive(Debug)]
struct Package {
    url: String,
    sha256: String,
    dir: PathBuf,
}

impl Shown {
    /// Keeps `package` for [`KEPT`] in place of the one before it, which is deleted.
    fn keep(&self, package: Package) {
        let dir = package.dir.clone();
        let before = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(package);
        if let Some(before) = before {
            let _ = std::fs::remove_dir_all(before.dir);
        }
        self.forget_later(dir);
    }

    /// Keeps `package` for when its install is asked for again, unless another one has been
    /// shown since. Then it's deleted.
    fn keep_for_retry(&self, package: Package) {
        let dir = package.dir.clone();
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(package);
            drop(slot);
            self.forget_later(dir);
        } else {
            drop(slot);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn forget_later(&self, dir: PathBuf) {
        let shown = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(KEPT).await;
            if let Some(package) = shown.take_if(|package| package.dir == dir) {
                let _ = std::fs::remove_dir_all(package.dir);
            }
        });
    }

    fn take_if(&self, wanted: impl Fn(&Package) -> bool) -> Option<Package> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|package| wanted(package))
    }
}

/// Why a package wasn't shown or installed.
type Refusal = (StatusCode, String);

/// The address, if it's one a package may be fetched from.
fn checked(url: &str) -> Result<String, Refusal> {
    let url = url.trim();
    if url.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "url is empty".into()));
    }
    // `curl` understands every scheme it was built with, so one gate here keeps the endpoint
    // from acting as a proxy for file:/ftp:/gopher: or anything else a hostile URL could reach.
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err((
            StatusCode::BAD_REQUEST,
            "only http:// and https:// URLs are allowed".into(),
        ));
    }
    Ok(url.to_owned())
}

/// Downloads the package at `url` into a folder of its own, and answers with its SHA-256.
async fn fetch(url: String, dest: &std::path::Path) -> Result<String, Refusal> {
    let dest = dest.to_owned();
    tokio::task::spawn_blocking(move || packages::install_url(&url, &dest))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
        .map_err(|why| (StatusCode::BAD_GATEWAY, why))
}

/// Runs in a task of its own, so a page that closes mid-download doesn't leave the download
/// behind.
async fn to_the_end(work: impl Future<Output = Response> + Send + 'static) -> Response {
    tokio::spawn(work)
        .await
        .unwrap_or_else(|e| refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Says what the package at an address is, without installing it.
pub(super) async fn inspect(State(state): State<AppState>, Json(body): Json<Inspect>) -> Response {
    let url = match checked(&body.url) {
        Ok(url) => url,
        Err((status, why)) => return refused(status, why),
    };
    let host = state.0.host.clone();
    to_the_end(async move {
        let dest = match host.new_stage() {
            Ok(dest) => dest,
            Err(why) => return refused(StatusCode::INTERNAL_SERVER_ERROR, why),
        };
        let inspected = async {
            let sha256 = fetch(url.clone(), &dest)
                .await
                .map_err(|(status, why)| refused(status, why))?;
            packages::read_manifest(&dest)
                .map(|manifest| Inspected::new(&manifest, sha256))
                .map_err(|why| refused(StatusCode::BAD_REQUEST, why))
        }
        .await;
        match inspected {
            Ok(inspected) => {
                state.0.shown.keep(Package {
                    url,
                    sha256: inspected.sha256.clone(),
                    dir: dest,
                });
                Json(inspected).into_response()
            }
            Err(refusal) => {
                let _ = std::fs::remove_dir_all(&dest);
                refusal
            }
        }
    })
    .await
}

pub(super) async fn install(State(state): State<AppState>, Json(body): Json<Install>) -> Response {
    let url = match checked(&body.url) {
        Ok(url) => url,
        Err((status, why)) => return refused(status, why),
    };
    let host = state.0.host.clone();
    // Its id isn't known until the package is in, so it's claimed only from then on.
    to_the_end(async move {
        let shown = state
            .0
            .shown
            .take_if(|package| package.url == url && body.sha256.as_ref() == Some(&package.sha256));
        let fetched = shown.is_some();
        let dest = match shown.map_or_else(|| host.new_stage(), |package| Ok(package.dir)) {
            Ok(dest) => dest,
            Err(why) => return refused(StatusCode::INTERNAL_SERVER_ERROR, why),
        };
        // Set while `dest` is the package the person was shown and nothing is wrong with it: a
        // refusal then only asks for an approval, or to wait, and the next request needs it.
        let mut retry = false;
        let placed = async {
            if !fetched {
                let sha256 = fetch(url.clone(), &dest)
                    .await
                    .map_err(|(status, why)| refused(status, why))?;
                if body.sha256.as_ref().is_some_and(|shown| *shown != sha256) {
                    return Err(refused(
                        StatusCode::CONFLICT,
                        "the package at that address has changed since its details were shown. \
                         Look at it again before installing it."
                            .into(),
                    ));
                }
            }
            retry = body.sha256.is_some();
            let id = unapproved_full_access(&dest, None, Approved::all(body.approve_full_access))
                .map_err(|(status, why)| refused(status, why))?;
            let _claim = host
                .claim(&id, irori_core::PackageWork::Installing)
                .map_err(|underway| refused_underway(&underway))?;
            retry = false;
            // An official extension may have kept a private key under this id. This package is
            // another one, whatever it calls itself.
            if !host.packages_dir().join(id.as_str()).exists() {
                state.0.core.clear_extension_storage(&id, &[]);
            }
            host.install_package(dest.clone())
                .map_err(|why| refused(StatusCode::BAD_REQUEST, why))
        }
        .await;
        match placed {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(refusal) => {
                match body.sha256.filter(|_| retry) {
                    Some(sha256) => state.0.shown.keep_for_retry(Package {
                        url,
                        sha256,
                        dir: dest,
                    }),
                    None => {
                        let _ = std::fs::remove_dir_all(&dest);
                    }
                }
                refusal
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_that_takes_webhooks_is_shown_as_one() -> anyhow::Result<()> {
        let shown = |webhook: bool| {
            let manifest: ExtensionManifest = toml::from_str(&format!(
                r#"
                    [extension]
                    id = "lamp"
                    name = "Lamp"
                    version = "0.2.0"
                    irori = ">=1.10.0"

                    [[contributes.protocol]]
                    iot_class = "cloud_push"
                    entity_kinds = ["switch"]
                    run = {{ command = "bin/lamp" }}
                    webhook = {webhook}
                "#
            ))?;
            anyhow::Ok(Inspected::new(&manifest, String::new()).webhook)
        };
        assert!(shown(true)?);
        assert!(!shown(false)?);
        Ok(())
    }
}
