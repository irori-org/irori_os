//! Installing an extension by the address of its package (`docs/specs/extensions.md` §3).
//!
//! Nothing is known about such a package until it has been downloaded, so there are two steps:
//! `inspect` downloads it, answers with what its manifest says, and deletes it; `install`
//! downloads it and installs it. `inspect` answers with the package's SHA-256, and `install`
//! refuses a package with another one, so what is installed is what the person was shown.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_types::ExtensionManifest;
use serde::{Deserialize, Serialize};

use super::{AppState, refused, refused_underway, unapproved_full_access};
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
    #[serde(flatten)]
    origin: Origin,
    full_access: bool,
    /// Whether it makes Irori reachable from the internet.
    expose: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    network: Vec<String>,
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
            origin: info.into(),
            full_access: manifest.permissions.full_access(),
            expose: manifest.permissions.expose,
            network: manifest
                .permissions
                .network
                .iter()
                .map(ToString::to_string)
                .collect(),
            sha256,
        }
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
            let sha256 = fetch(url, &dest)
                .await
                .map_err(|(status, why)| refused(status, why))?;
            packages::read_manifest(&dest)
                .map(|manifest| Inspected::new(&manifest, sha256))
                .map_err(|why| refused(StatusCode::BAD_REQUEST, why))
        }
        .await;
        let _ = std::fs::remove_dir_all(&dest);
        match inspected {
            Ok(inspected) => Json(inspected).into_response(),
            Err(refusal) => refusal,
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
        let dest = match host.new_stage() {
            Ok(dest) => dest,
            Err(why) => return refused(StatusCode::INTERNAL_SERVER_ERROR, why),
        };
        let placed = async {
            let sha256 = fetch(url, &dest)
                .await
                .map_err(|(status, why)| refused(status, why))?;
            if body.sha256.is_some_and(|shown| shown != sha256) {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "the package at that address has changed since its details were shown. \
                     Look at it again before installing it."
                        .into(),
                ));
            }
            let id = unapproved_full_access(&dest, None, body.approve_full_access)
                .map_err(|(status, why)| refused(status, why))?;
            let _claim = host
                .claim(&id, irori_core::PackageWork::Installing)
                .map_err(|underway| refused_underway(&underway))?;
            host.install_package(dest.clone())
                .map_err(|why| refused(StatusCode::BAD_REQUEST, why))
        }
        .await;
        match placed {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(refusal) => {
                let _ = std::fs::remove_dir_all(&dest);
                refusal
            }
        }
    })
    .await
}
