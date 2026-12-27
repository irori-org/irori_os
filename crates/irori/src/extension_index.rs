//! The index of extension releases: which versions of each official extension are published, which
//! Irori each one needs, and where its packages are.
//!
//! An extension is released with Irori (`v1.10.0`) or on a tag of its own (`ext-tplink-v0.3.1`).
//! Every release adds what it holds to one file, published at a fixed address, so finding the
//! newest version that fits takes one plain download and not GitHub's API, which answers only 60
//! questions an hour. `cargo xtask extension-index` writes the file; `docs/specs/extensions.md`
//! §3 describes it.
//!
//! It is read with the look for a newer Irori (`self_update`), and before an install or an update
//! when it hasn't been read lately. The last good copy is kept in the data folder. A page never
//! waits for it, and an install without it gets the version this build shipped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use irori_types::{CoreRequirement, ExtensionId, Version};
use serde::Deserialize;

use crate::packages::{Download, Official, RELEASES_URL};

/// The release that holds the index, and the index in it.
const ASSET: &str = "extension-index/index.json";

const WHAT: &str = "The index of extension releases";

/// The one layout of the index this build can read.
const FORMAT: u32 = 1;

/// The last good copy, in the data folder. A backup leaves it out, and a restore never takes one.
pub const FILE: &str = "extension-index.json";

/// How long a file gets to arrive, with somebody waiting for an install to start, and the most of
/// it that is read.
const PATIENCE: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// How old a read may be for an install to go by it.
const LATELY: Duration = Duration::from_secs(60 * 60);

/// How long after a failed read the next install goes without another. Reinstalling every
/// extension after a restore would otherwise wait for each of them.
const AFTER_FAILURE: Duration = Duration::from_secs(60);

static TRIED: Tried = Tried::new();

/// When this process last tried to download something, and whether it did.
pub struct Tried(Mutex<Option<(Instant, bool)>>);

impl Tried {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub fn now(&self, read: bool) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), read));
    }

    /// Whether the last try was read, unless that is longer ago than `lately`, or than
    /// [`AFTER_FAILURE`] when it wasn't.
    pub fn lately(&self, lately: Duration) -> Option<bool> {
        let (at, read) = (*self.0.lock().unwrap_or_else(PoisonError::into_inner))?;
        (at.elapsed() < if read { lately } else { AFTER_FAILURE }).then_some(read)
    }
}

/// The index as last read. Empty until then.
static INDEX: RwLock<Vec<Release>> = RwLock::new(Vec::new());

/// Where the last good copy is kept. Unset in a process that never opens a home.
static KEPT: OnceLock<PathBuf> = OnceLock::new();

/// One published version of one extension.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Release {
    id: ExtensionId,
    version: Version,
    irori: CoreRequirement,
    /// The GitHub release it's in.
    tag: String,
    #[serde(default)]
    full_access: bool,
    #[serde(default)]
    expose: bool,
    #[serde(default)]
    network: Vec<String>,
    /// By build target, such as `aarch64-unknown-linux-musl`.
    packages: BTreeMap<String, Package>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Package {
    file: String,
    sha256: String,
}

impl Release {
    /// The tag and the file names become part of a web address, so neither may hold anything
    /// that leads elsewhere.
    fn is_sound(&self) -> bool {
        let name = |text: &str| {
            !text.is_empty()
                && !text.starts_with('.')
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        };
        name(&self.tag) && self.packages.values().all(|package| name(&package.file))
    }
}

/// Reads an index. A release this build can't make sense of is left out, so one written for a
/// later Irori doesn't hide the others.
fn parse(bytes: &[u8]) -> Result<Vec<Release>, String> {
    #[derive(Deserialize)]
    struct File {
        format: u32,
        extensions: Vec<serde_json::Value>,
    }
    let file: File = serde_json::from_slice(bytes)
        .map_err(|error| format!("The index of extension releases cannot be read: {error}."))?;
    if file.format != FORMAT {
        return Err(format!(
            "The index of extension releases has format {}, and this Irori reads format {FORMAT}.",
            file.format
        ));
    }
    Ok(file
        .extensions
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Release>(entry).ok())
        .filter(Release::is_sound)
        .collect())
}

/// Takes up the copy kept in `data`, and keeps later ones there.
pub fn open(data: &Path) {
    let path = data.join(FILE);
    if let Ok(bytes) = std::fs::read(&path) {
        match parse(&bytes) {
            Ok(releases) => set(releases),
            Err(why) => tracing::warn!(path = %path.display(), "{why}"),
        }
    }
    let _ = KEPT.set(path);
}

fn set(releases: Vec<Release>) {
    *INDEX.write().unwrap_or_else(PoisonError::into_inner) = releases;
}

/// Downloads the index and keeps it. A failure changes nothing: the copy from before stays in
/// use. A development build has no use for it (`packages::offered`) and doesn't ask.
pub async fn refresh() -> Result<(), String> {
    if !crate::packages::is_distributed_release() {
        return Ok(());
    }
    let read = fetch(&format!("{RELEASES_URL}/{ASSET}"), WHAT)
        .await
        .and_then(|bytes| Ok((parse(&bytes)?, bytes)));
    TRIED.now(read.is_ok());
    let (releases, bytes) = read?;
    set(releases);
    if let Some(path) = KEPT.get() {
        keep(path, &bytes)
            .map_err(|error| format!("Could not save the index of extension releases: {error}."))?;
    }
    Ok(())
}

/// Refreshes the index before an install or an update, unless that was done lately. Whoever asked
/// for the install has asked for a download already, so this doesn't wait for `[updates] check`.
/// Without an answer, what is known already decides.
pub async fn refresh_for_install() {
    if TRIED.lately(LATELY).is_some() {
        return;
    }
    if let Err(why) = refresh().await {
        tracing::info!("{why}");
    }
}

/// Downloads a small file that Irori publishes. `what` names it in an error.
pub async fn fetch(url: &str, what: &str) -> Result<Vec<u8>, String> {
    tokio::time::timeout(PATIENCE, fetch_patiently(url, what))
        .await
        .unwrap_or_else(|_| Err(format!("{what} took too long to arrive.")))
}

async fn fetch_patiently(url: &str, what: &str) -> Result<Vec<u8>, String> {
    let unreachable = |error: reqwest::Error| format!("{what} could not be downloaded: {error}.");
    let mut response = crate::self_update::client()?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(unreachable)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err(format!("{what} is too large to read."));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Written beside and renamed, so a stop halfway leaves the copy from before.
pub fn keep(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = path.with_added_extension("new");
    std::fs::write(&new, bytes)?;
    std::fs::rename(&new, path)
}

/// Each of `catalog` at the newest version published for this Irori and this machine.
pub fn resolve_all(catalog: Vec<Official>) -> Vec<Official> {
    let Ok(core) = Version::try_from(irori_types::VERSION) else {
        return catalog;
    };
    let releases = INDEX.read().unwrap_or_else(PoisonError::into_inner);
    catalog
        .into_iter()
        .map(|item| resolve(item, &releases, &core, env!("IRORI_TARGET")))
        .collect()
}

/// `item` as the newest of `releases` that fits `core` and has a package for `target`, or as it
/// was when none is newer. What it may reach comes from the release too: the card has to describe
/// the version that would arrive. A pre-release is only ever installed by its address.
fn resolve(item: Official, releases: &[Release], core: &Version, target: &str) -> Official {
    let newest = releases
        .iter()
        .filter(|release| release.id == item.id && release.version > item.version)
        .filter(|release| release.version.pre_release().is_none() && release.irori.matches(core))
        .filter_map(|release| Some((release, release.packages.get(target)?)))
        .max_by(|(a, _), (b, _)| a.version.cmp(&b.version));
    let Some((release, package)) = newest else {
        return item;
    };
    Official {
        version: release.version.clone(),
        full_access: release.full_access,
        expose: release.expose,
        network: release.network.clone(),
        release: Some(Download {
            tag: release.tag.clone(),
            file: package.file.clone(),
            sha256: package.sha256.clone(),
        }),
        ..item
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by `cargo xtask extension-index` and checked by its test, so what is published and
    /// what is read here can't drift apart.
    const PUBLISHED: &[u8] = include_bytes!("../../../fixtures/extension-index/index.json");
    const TARGET: &str = "aarch64-unknown-linux-musl";

    fn version(text: &str) -> Version {
        Version::try_from(text).expect("a version")
    }

    fn tplink(shipped: &str) -> Official {
        Official {
            version: version(shipped),
            ..crate::packages::official()
                .into_iter()
                .find(|item| item.id.as_str() == "tplink")
                .expect("in the catalog")
        }
    }

    /// The version offered to an Irori `core` that shipped `shipped`, and the tag it's in.
    fn offered(shipped: &str, core: &str) -> (String, Option<String>) {
        let releases = parse(PUBLISHED).expect("the published index is readable");
        let item = resolve(tplink(shipped), &releases, &version(core), TARGET);
        (item.version.to_string(), item.release.map(|from| from.tag))
    }

    #[test]
    fn the_newest_release_that_fits_is_offered_whichever_tag_it_came_from() {
        let from = |tag: &str| Some(tag.to_owned());
        // 0.3.1 was released on its own; 0.4.0 arrived with Irori 1.11.0 and still runs on 1.10.
        assert_eq!(
            offered("0.3.0", "1.9.0"),
            ("0.3.1".into(), from("ext-tplink-v0.3.1"))
        );
        assert_eq!(
            offered("0.3.0", "1.10.0"),
            ("0.4.0".into(), from("v1.11.0"))
        );
        // 0.10.0 needs 2.0.0, and is newer than 0.4.0 though it sorts before it as text.
        assert_eq!(
            offered("0.3.0", "2.0.0"),
            ("0.10.0".into(), from("ext-tplink-v0.10.0"))
        );
    }

    #[test]
    fn what_this_irori_shipped_stays_when_nothing_newer_fits() {
        // The same version, and an older one, are left to the release this build is from.
        assert_eq!(offered("0.4.0", "1.10.0"), ("0.4.0".into(), None));
        assert_eq!(offered("0.5.0", "1.10.0"), ("0.5.0".into(), None));
        // And nothing is offered for a machine no package was built for.
        let releases = parse(PUBLISHED).expect("readable");
        let item = resolve(
            tplink("0.3.0"),
            &releases,
            &version("1.10.0"),
            "riscv64gc-unknown-linux-gnu",
        );
        assert_eq!(item.release, None);
    }

    #[test]
    fn a_release_is_described_by_its_own_permissions() {
        let releases = parse(PUBLISHED).expect("readable");
        assert!(!tplink("0.3.0").full_access);
        let item = resolve(tplink("0.3.0"), &releases, &version("2.0.0"), TARGET);
        assert!(item.full_access && item.expose);
        assert_eq!(item.network, ["example.com"]);
    }

    #[test]
    fn an_entry_that_cannot_be_used_does_not_hide_the_others() {
        let mut index: serde_json::Value = serde_json::from_slice(PUBLISHED).expect("JSON");
        let entries = index["extensions"].as_array_mut().expect("a list");
        let sound = entries.len();
        let mut elsewhere = entries[0].clone();
        elsewhere["tag"] = "../../../someone/else".into();
        let mut later = entries[0].clone();
        later["irori"] = "a requirement of a kind not known yet".into();
        let mut prerelease = entries[0].clone();
        prerelease["version"] = "9.0.0-beta.1".into();
        entries.extend([elsewhere, later, prerelease]);
        let releases = parse(index.to_string().as_bytes()).expect("still readable");
        assert_eq!(releases.len(), sound + 1);
        let item = resolve(tplink("0.3.0"), &releases, &version("1.9.0"), TARGET);
        assert_eq!(item.version, version("0.3.1"), "not the pre-release");
    }

    #[tokio::test]
    async fn the_index_is_read_from_its_one_address_and_kept() {
        let base =
            crate::packages::tests::release_host(vec![(format!("/{ASSET}"), PUBLISHED.to_vec())]);
        let bytes = fetch(&format!("{base}/{ASSET}"), WHAT)
            .await
            .expect("downloaded");
        let data = tempfile::tempdir().expect("temp dir");
        let path = data.path().join("extension-index.json");
        keep(&path, &bytes).expect("kept");
        assert_eq!(std::fs::read(&path).expect("there"), PUBLISHED);

        let empty = crate::packages::tests::release_host(Vec::new());
        assert!(
            fetch(&format!("{empty}/{ASSET}"), WHAT).await.is_err(),
            "404 is not an index"
        );
    }

    #[test]
    fn another_format_is_refused_whole() {
        assert!(parse(br#"{"format": 2, "extensions": []}"#).is_err());
        assert!(parse(b"<html>Not Found</html>").is_err());
    }
}
