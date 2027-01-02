//! Official catalog, and how a click on Install turns a listing into a package on disk.
//!
//! Source of the code is this repo. The running binary never links it. Install copies a package
//! into `$DATA/extensions/<id>/` from, in order: packages shipped beside the binary
//! (`IRORI_OFFICIAL_PACKAGES` or `/usr/share/irori/extensions`), a checkout of this repo (builds
//! the crate — only when this isn't the release workflow's own binary, and cargo is on its
//! PATH, so a distributed release always downloads instead, the same as a machine with no
//! checkout at all), or a GitHub release of this repo.
//!
//! That is for the version this build shipped with. When the index of extension releases lists a
//! newer one that fits this Irori, a released build downloads that instead (`extension_index`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use irori_types::{ExtensionId, LicenseExpression, Name, SourceUrl, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const CATALOG: &str = include_str!("../../../extensions/official.toml");

/// Where release assets are downloaded from: `<this>/<tag>/<asset>`. A build can be pointed at
/// another host with `IRORI_RELEASES_URL`, to test releases without publishing any. It is read
/// when Irori is compiled and not when it runs, so nothing can redirect an installed Irori.
pub const RELEASES_URL: &str = match option_env!("IRORI_RELEASES_URL") {
    Some(url) => url,
    None => "https://github.com/nicosandller/irori_os/releases/download",
};

/// One official extension, as the Extensions page lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Official {
    pub id: ExtensionId,
    pub name: Name,
    pub category: String,
    pub description: String,
    /// The extension's own version, not Irori's: the one its manifest declares, raised when its
    /// package changes. This is the version Install fetches, and an installed copy with an older
    /// one is offered the update. In the catalog it is the version this build of Irori shipped;
    /// [`offered`] raises it to a newer release that fits. Kept in step with the manifest by
    /// `the_catalog_has_the_version_each_manifest_declares`.
    pub version: Version,
    pub source: String,
    /// The crate its program is built from. Absent for one that has no program, such as one that
    /// only brings a dashboard.
    #[serde(rename = "crate", default, skip_serializing_if = "Option::is_none")]
    pub crate_name: Option<String>,
    /// What its program is called, and what its packages are named after.
    pub bin: String,
    /// Whether installing it means full access to this machine. The Extensions page says so in
    /// those words, and the install route refuses until that is explicitly approved. This has to
    /// live in the catalog, not only in the manifest: a not-yet-installed extension's manifest
    /// isn't on disk on a machine that downloaded the binary. Kept in step with the manifest by
    /// `the_catalog_says_full_access_exactly_when_the_manifest_does`.
    #[serde(default)]
    pub full_access: bool,
    /// Whether it makes Irori reachable from the internet (`expose` in the manifest). Asked about
    /// before an install as `full_access` is, and kept in step by the same test.
    #[serde(default)]
    pub expose: bool,
    /// The internet hosts it connects to, as its manifest's `permissions.network`: a cloud
    /// extension's card says so before it's installed (tenet 10). In the catalog for the same
    /// reason as `full_access`, and kept in step by the same test.
    #[serde(default)]
    pub network: Vec<String>,
    /// The release to download `version` from, when it isn't the one this build shipped. Set by
    /// `extension_index::resolve`, never by the catalog file.
    #[serde(skip)]
    pub release: Option<Download>,
}

/// One package of an extension release, as the index gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub tag: String,
    pub file: String,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
struct CatalogFile {
    #[serde(flatten)]
    origin: Origin,
    extension: Vec<Official>,
}

/// Who wrote an extension, under what licence, and where its source is: what its author says
/// about it, not checked (`docs/specs/extensions.md` §5). `None` is shown as "not given".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<irori_types::Author>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<LicenseExpression>,
    /// `repository` in the catalog file, where `source` is an extension's folder in this repo.
    #[serde(default, alias = "repository", skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceUrl>,
}

impl From<&irori_types::ExtensionInfo> for Origin {
    fn from(info: &irori_types::ExtensionInfo) -> Self {
        Self {
            author: info.author.clone(),
            license: info.license.clone(),
            source: info.source.clone(),
        }
    }
}

fn catalog_file() -> CatalogFile {
    toml::from_str(CATALOG).expect("extensions/official.toml is valid")
}

/// What every official extension says about itself. Kept in step with the manifests by
/// `the_catalog_has_the_origin_each_manifest_declares`.
pub fn official_origin() -> Origin {
    catalog_file().origin
}

/// Every official extension, in catalog order.
pub fn official() -> Vec<Official> {
    catalog_file().extension
}

pub fn official_by_id(id: &ExtensionId) -> Option<Official> {
    official().into_iter().find(|item| &item.id == id)
}

/// Every official extension at the version Install and Update fetch now: the one this build
/// shipped, or a newer release that fits it. Only a released build looks past its own catalog; a
/// development build installs what its checkout holds.
pub fn offered() -> Vec<Official> {
    if is_distributed_release() {
        crate::extension_index::resolve_all(official())
    } else {
        official()
    }
}

impl Official {
    /// Whether a person has to approve it before it is installed or updated.
    pub fn needs_approval(&self) -> bool {
        self.full_access || self.expose
    }
}

pub fn offered_by_id(id: &ExtensionId) -> Option<Official> {
    offered().into_iter().find(|item| &item.id == id)
}

/// An official extension's icon, compiled into this binary so the Extensions page can show it
/// before the extension is installed: a not-yet-installed extension's package isn't on disk on a
/// machine that downloaded the binary. The same file its package carries, which
/// `each_official_icon_is_the_one_its_package_carries` keeps true.
pub fn official_icon(id: &ExtensionId) -> Option<&'static str> {
    Some(match id.as_str() {
        "demo" => include_str!("../../../extensions/demo/icon.svg"),
        "esphome" => include_str!("../../../extensions/protocols/esphome/icon.svg"),
        "onvif" => include_str!("../../../extensions/protocols/onvif/icon.svg"),
        "cast" => include_str!("../../../extensions/protocols/cast/icon.svg"),
        "mqtt" => include_str!("../../../extensions/protocols/mqtt/icon.svg"),
        "tplink" => include_str!("../../../extensions/protocols/tplink/icon.svg"),
        "tuya" => include_str!("../../../extensions/protocols/tuya/icon.svg"),
        "cloudflared" => include_str!("../../../extensions/protocols/cloudflared/icon.svg"),
        "airgradient" => include_str!("../../../extensions/protocols/airgradient/icon.svg"),
        "bambu" => include_str!("../../../extensions/protocols/bambu/icon.svg"),
        "echonet" => include_str!("../../../extensions/protocols/echonet/icon.svg"),
        "zigbee" => include_str!("../../../extensions/protocols/zigbee/icon.svg"),
        "matter" => include_str!("../../../extensions/protocols/matter/icon.svg"),
        "switchbot" => include_str!("../../../extensions/protocols/switchbot/icon.svg"),
        "ecoflow" => include_str!("../../../extensions/protocols/ecoflow/icon.svg"),
        "tesla" => include_str!("../../../extensions/protocols/tesla/icon.svg"),
        "petkit" => include_str!("../../../extensions/protocols/petkit/icon.svg"),
        "eufy" => include_str!("../../../extensions/protocols/eufy/icon.svg"),
        "met_no" => include_str!("../../../extensions/protocols/met_no/icon.svg"),
        "forecast_solar" => {
            include_str!("../../../extensions/protocols/forecast_solar/icon.svg")
        }
        "ical" => include_str!("../../../extensions/protocols/ical/icon.svg"),
        "homeassistant" => include_str!("../../../extensions/protocols/homeassistant/icon.svg"),
        "automations" => include_str!("../../../extensions/automations/icon.svg"),
        "files" => include_str!("../../../extensions/files/icon.svg"),
        "energy" => include_str!("../../../extensions/energy/icon.svg"),
        _ => return None,
    })
}

/// Where installed packages live (`$DATA/extensions`).
pub fn packages_dir(data: &Path) -> PathBuf {
    data.join("extensions")
}

/// The file an official install leaves in its package, and an install from anywhere else never
/// does: what says a package came from the catalog and not from whoever chose its id.
const OFFICIAL_MARK: &str = ".irori-official";

/// The same for an install from the list of extensions from other authors
/// (`docs/specs/extensions.md` §3.1). It says that the package was the reviewed one. A package can
/// name any id and any author, so those can't say it.
const LISTED_MARK: &str = ".irori-listed";

const MARKS: [&str; 2] = [OFFICIAL_MARK, LISTED_MARK];

/// Whether the package installed as `id` was put there by an install from the list.
pub fn is_listed_install(packages: &Path, id: &ExtensionId) -> bool {
    packages.join(id.as_str()).join(LISTED_MARK).is_file()
}

/// Installs the reviewed package at `url` into `dest` and marks it as such. Nothing is unpacked
/// from a download that isn't `size` bytes with this SHA-256.
pub fn install_listed(url: &str, sha256: &str, size: u64, dest: &Path) -> Result<(), String> {
    let archive = download(url, dest, Some(size))?;
    if digest(&archive)? != sha256 {
        return Err("the package is not the one that was reviewed: its SHA-256 differs".into());
    }
    install_archive(&archive, dest)?;
    let _ = fs::remove_file(&archive);
    fs::write(dest.join(LISTED_MARK), "").map_err(|e| e.to_string())
}

/// Whether the package installed as `id` under `packages` is the catalog's: the id is one the
/// catalog has, and the package was put there by an official install. Trusted with regular users
/// (`docs/specs/access.md` §4.1) on this and not on the name, which anything can be called.
pub fn is_official_install(packages: &Path, id: &ExtensionId) -> bool {
    static CATALOG_IDS: std::sync::OnceLock<std::collections::BTreeSet<ExtensionId>> =
        std::sync::OnceLock::new();
    CATALOG_IDS
        .get_or_init(|| official().into_iter().map(|item| item.id).collect())
        .contains(id)
        && packages.join(id.as_str()).join(OFFICIAL_MARK).is_file()
}

/// What the package installed as `id` keeps through an uninstall, in its manifest's words. Only an
/// official one keeps anything: whatever is installed under that id next is then the same
/// extension, and not somebody else's that would read it.
pub fn kept_after_uninstall(packages: &Path, id: &ExtensionId) -> Vec<String> {
    if !is_official_install(packages, id) {
        return Vec::new();
    }
    let Ok(manifest) = read_manifest(&packages.join(id.as_str())) else {
        return Vec::new();
    };
    let protocols = manifest.contributes.protocol.into_iter();
    protocols
        .flat_map(|protocol| protocol.keeps)
        .map(|kept| kept.label)
        .collect()
}

/// The version in the manifest of the package installed as `id` under `packages`.
pub fn installed_version(packages: &Path, id: &str) -> Option<Version> {
    let manifest = read_manifest(&packages.join(id)).ok()?;
    Some(manifest.extension.version)
}

/// The manifest of the package installed as `id`, or why it can't be read, when that package isn't
/// the catalog's: it was installed by its address, whatever it calls itself, or by an Irori from
/// before 1.5.0, which didn't mark the official ones. `None` for the catalog's own, and for an
/// extension with no package.
pub fn unofficial_manifest(
    packages: &Path,
    id: &ExtensionId,
) -> Option<Result<irori_types::ExtensionManifest, String>> {
    let dir = packages.join(id.as_str());
    (dir.is_dir() && !is_official_install(packages, id)).then(|| read_manifest(&dir))
}

/// The manifest of the package in `dir`.
pub fn read_manifest(dir: &Path) -> Result<irori_types::ExtensionManifest, String> {
    let path = dir.join("irori-extension.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    irori_protocol::parse_manifest(&text)
}

/// Install an official extension into `dest` (`packages_dir/<id>`), and mark it the catalog's.
///
/// A release that can't be downloaded fails an update, which would otherwise put an older version
/// in place of the installed one. A first install falls back to the version this build shipped,
/// so a machine that carries its packages can still install them without the internet.
pub fn install_official(item: &Official, dest: &Path, updating: bool) -> Result<(), String> {
    install_official_from(RELEASES_URL, item, dest, updating, fetch_official)
}

fn install_official_from(
    base: &str,
    item: &Official,
    dest: &Path,
    updating: bool,
    shipped: impl Fn(&Official, &Path) -> Result<(), String>,
) -> Result<(), String> {
    match &item.release {
        Some(release) => match install_release(base, release, dest) {
            Err(why) if !updating => {
                tracing::warn!(
                    extension = %item.id,
                    version = %item.version,
                    "{why}; installing the version this Irori was released with"
                );
                // Unpacking can stop partway, and two versions must not end up in one package.
                fs::remove_dir_all(dest).map_err(|e| e.to_string())?;
                fs::create_dir_all(dest).map_err(|e| e.to_string())?;
                shipped(item, dest)?;
            }
            placed => placed?,
        },
        None => shipped(item, dest)?,
    }
    fs::write(dest.join(OFFICIAL_MARK), item.id.as_str()).map_err(|e| e.to_string())
}

fn fetch_official(item: &Official, dest: &Path) -> Result<(), String> {
    if let Some(dir) = official_packages_dir()
        && let Ok(()) = copy_package(&dir.join(item.id.as_str()), dest)
    {
        return Ok(());
    }
    // Building from a checkout is a developer convenience, not something the binary this repo
    // actually ships should ever do: that binary runs on machines that may well have the repo
    // cloned too (this one, for instance), and a real install should exercise the same GitHub
    // download every other consumer's install does. `cfg!(debug_assertions)` can't tell those
    // apart — `cargo xtask install` builds in release mode too — so this checks what actually
    // does instead; see `is_distributed_release`.
    if !is_distributed_release() {
        match workspace_root() {
            Some(root) if cargo_runnable() => return build_from_checkout(item, &root, dest),
            // A checkout is there but unusable: pointing at "run from a checkout" as the fix
            // would send them right back to the path that was just ruled out.
            Some(_) => {
                return download_github(
                    item,
                    dest,
                    "this checkout has no cargo on its PATH to build with",
                );
            }
            None => {
                return download_github(
                    item,
                    dest,
                    "in a git checkout, Install builds from source",
                );
            }
        }
    }
    download_github(
        item,
        dest,
        "a distributed release always downloads, never builds from a checkout",
    )
}

/// Whether this reports a released version rather than a development build (`0.7.0-dev`): the
/// release workflow sets `IRORI_VERSION`, and a build made with `HEAD` sitting on an exact release
/// tag picks the same version up on its own (see `irori_types`'s `build.rs`) — both cases where
/// downloading is the right call even for a checkout with a perfectly good cargo in it. A plain
/// `cargo build`, `cargo build --release`, and `cargo xtask install` all report a `-dev` version,
/// which the release workflow never tags.
///
/// A tagged `HEAD` alone isn't enough, though: it says nothing about the working tree, so
/// building at a tag with local edits still reports that tag's version. `COMMIT` (`build.rs` in
/// `crates/irori`) carries the `-modified` suffix for that case, so it's checked too — otherwise
/// a checkout with real local changes would quietly install the stale, unmodified GitHub asset
/// instead of building what's actually on disk.
pub fn is_distributed_release() -> bool {
    release_build(irori_types::VERSION, crate::build_info::COMMIT)
}

fn release_build(version: &str, commit: &str) -> bool {
    !version.ends_with("-dev") && !commit.ends_with("-modified")
}

fn cargo_runnable() -> bool {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    command_runs(&cargo)
}

fn command_runs(cmd: &str) -> bool {
    Command::new(cmd)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Install from a tarball URL (non-official, or a pinned official asset).
///
/// The archive comes from an untrusted source, so tar is used only to read: every member name
/// is checked to stay inside `dest`, and each regular file's bytes are written by us, so a
/// `..` member or a symlink inside the archive can never land outside `dest`.
///
/// Answers with the archive's SHA-256, in hex: how an install can tell that what it fetched is
/// the package a person was shown.
pub fn install_url(url: &str, dest: &Path) -> Result<String, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("only http:// and https:// URLs are allowed".into());
    }
    let archive = download(url, dest, None)?;
    let digest = digest(&archive)?;
    install_archive(&archive, dest)?;
    let _ = fs::remove_file(&archive);
    Ok(digest)
}

/// Install a package the index lists, once it matches the checksum the index gives for it.
/// Nothing is unpacked when it doesn't.
fn install_release(base: &str, release: &Download, dest: &Path) -> Result<(), String> {
    let url = format!("{base}/{}/{}", release.tag, release.file);
    let archive =
        download(&url, dest, None).map_err(|why| format!("could not download {url}: {why}"))?;
    if digest(&archive)? != release.sha256 {
        let _ = fs::remove_file(&archive);
        return Err(format!(
            "the download from {url} does not match its published checksum"
        ));
    }
    install_archive(&archive, dest)?;
    let _ = fs::remove_file(&archive);
    Ok(())
}

/// Downloads `url` into `dest` and answers with the file's path. When its `size` is known, a
/// download of another size is an error, and one that is larger is stopped there: it can't fill
/// the disk.
fn download(url: &str, dest: &Path, size: Option<u64>) -> Result<PathBuf, String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let archive = dest.join("download.tar.gz");
    // A download that stalls gives up instead of hanging: the install holds its extension's
    // claim until it ends, so a hang would refuse every Install, Update and Uninstall of it
    // until Irori restarts. Slow is fine; under 1 kB/s for a whole minute isn't.
    let args = [
        "-fsSL",
        "--connect-timeout",
        "30",
        "--speed-limit",
        "1024",
        "--speed-time",
        "60",
        url,
    ];
    let Some(size) = size else {
        run_to_file("curl", &args, &archive).inspect_err(|_| {
            let _ = fs::remove_file(&archive);
        })?;
        return Ok(archive);
    };
    // Counted here: `curl --max-filesize` did not stop a download of unknown length before 8.4.
    let mut curl = Command::new("curl")
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run curl: {e}"))?;
    let copied = curl.stdout.take().map_or(Ok(0), |out| {
        let mut file = fs::File::create(&archive)?;
        std::io::copy(
            &mut std::io::Read::take(out, size.saturating_add(1)),
            &mut file,
        )
    });
    let larger = matches!(copied, Ok(read) if read > size);
    if larger || copied.is_err() {
        let _ = curl.kill();
    }
    let status = curl.wait().map_err(|e| format!("curl: {e}"))?;
    let read = copied.map_err(|e| format!("could not save the download: {e}"))?;
    if !larger && !status.success() {
        return Err("curl failed".into());
    }
    if read != size {
        let found = if larger { "larger" } else { "smaller" };
        return Err(format!(
            "the package is not the one that was reviewed: it is {found} than {size} bytes"
        ));
    }
    Ok(archive)
}

fn digest(archive: &Path) -> Result<String, String> {
    sha256(archive).map_err(|e| format!("could not read the download: {e}"))
}

fn sha256(path: &Path) -> std::io::Result<String> {
    use std::fmt::Write as _;
    use std::io::Read as _;

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

/// Reads every member of `archive` and writes each regular file under `dest`, refusing names
/// that could escape it and link members, which `tar -x` would leave lying in wait. A written
/// file keeps the mode the archive records for its member, so a `bin/<name>` entry comes out
/// executable instead of landing at the 0644 that a plain `File::create` gives it.
fn install_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    let archive = archive.to_str().ok_or("package path is not UTF-8")?;
    let listing = run_captured("tar", &["-tzf", archive])?;
    let modes = member_modes(archive)?;
    for name in listing.lines() {
        let normalized = checked_member(name)?;
        if normalized.is_empty() {
            continue;
        }
        // Only an install says where a package came from; an archive can't.
        if MARKS
            .iter()
            .any(|mark| normalized.eq_ignore_ascii_case(mark))
        {
            continue;
        }
        if name.ends_with('/') {
            fs::create_dir_all(dest.join(&normalized)).map_err(|e| e.to_string())?;
            continue;
        }
        let out = dest.join(&normalized);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // `--`: a member name is never read as one of tar's options.
        run_to_file("tar", &["-xzOf", archive, "--", name], &out)?;
        if let Some(mode) = modes.get(&normalized) {
            fs::set_permissions(&out, PermissionsExt::from_mode(*mode))
                .map_err(|e| e.to_string())?;
        }
    }
    // A Mac's file system takes other spellings for the same name, more than upper case (`ﬃ` is
    // `ffi`). It is asked, rather than every one of them listed here.
    for mark in MARKS {
        if fs::symlink_metadata(dest.join(mark)).is_ok() {
            return Err(format!("the package has a file named `{mark}`"));
        }
    }
    Ok(())
}

/// Permission bits of every member of `archive`, keyed by member name as a context-free
/// listing names it. Both util-tar flavors open each verbose line with the ten-character mode
/// string (`-rwxr-xr-x … ./bin/demo`), and end it with the member name. The same `./` is
/// rubbed off a name here as [`checked_member`] rubs off the name in the short listing, so the
/// look-ups line up.
fn member_modes(archive: &str) -> Result<std::collections::BTreeMap<String, u32>, String> {
    let listing = run_captured("tar", &["-tvzpf", archive])?;
    let mut modes = std::collections::BTreeMap::new();
    for line in listing.lines() {
        let name = line
            .split_whitespace()
            .next_back()
            .unwrap_or("")
            .trim_start_matches("./")
            .trim_end_matches('/');
        let Some(mode) = tar_mode(line) else {
            continue;
        };
        if !name.is_empty() {
            modes.insert(name.to_owned(), mode);
        }
    }
    Ok(modes)
}

/// The `-rwxrwxrwx` part of a verbose tar line, as the raw bits, without the write bits of other
/// accounts: none of them may replace a program Irori runs. Anything other than a regular file or
/// a directory is left out, because we never write those. For a link it matters: its line ends
/// with the name of its target, which would get the link's `rwxrwxrwx`.
fn tar_mode(line: &str) -> Option<u32> {
    let mode = line.chars().take(10).collect::<String>();
    if mode.len() != 10 || !mode.starts_with(['-', 'd']) {
        return None;
    }
    let mut bits = 0u32;
    for group in 0..3 {
        let mut value = 0u32;
        for c in mode[1 + group * 3..4 + group * 3].chars() {
            value |= match c {
                'r' => 4,
                'w' => 2,
                'x' => 1,
                _ => 0,
            };
        }
        bits |= value << ((2 - group) * 3);
    }
    Some(bits & 0o755)
}

/// The path a member must land on under `dest`: its name with a leading root and a trailing
/// slash (on a directory) rubbed off. Refuses anything that could escape `dest` — an absolute
/// path, or a `..` or `.` component — because `tar -x` would happily follow both.
fn checked_member(name: &str) -> Result<String, String> {
    // A name tar could take for an option (`--to-command=…`). `--` keeps it a name anyway.
    if name.starts_with('-') {
        return Err(format!(
            "the package tarball has a suspicious member `{name}`"
        ));
    }
    let normalized = name
        .strip_prefix("./")
        .unwrap_or(name)
        .trim_end_matches('/');
    if normalized.is_empty() {
        return Ok(normalized.to_owned());
    }
    for part in normalized.split('/') {
        if part.is_empty() || part == ".." || part == "." {
            return Err(format!(
                "the package tarball has a suspicious member `{name}`"
            ));
        }
    }
    Ok(normalized.to_owned())
}

fn official_packages_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("IRORI_OFFICIAL_PACKAGES") {
        let path = PathBuf::from(dir);
        if path.is_dir() {
            return Some(path);
        }
    }
    let beside = PathBuf::from("/usr/share/irori/extensions");
    beside.is_dir().then_some(beside)
}

fn workspace_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("IRORI_WORKSPACE") {
        let path = PathBuf::from(dir);
        if path.join("extensions/official.toml").is_file() {
            return Some(path);
        }
    }
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join("extensions/official.toml").is_file() && dir.join("Cargo.toml").is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn build_from_checkout(item: &Official, root: &Path, dest: &Path) -> Result<(), String> {
    let source = root.join(&item.source);
    if !source.join("irori-extension.toml").is_file() {
        return Err(format!(
            "this checkout has no extension at {}",
            source.display()
        ));
    }
    let binary = match &item.crate_name {
        Some(crate_name) => Some(build_program(crate_name, &item.bin, root)?),
        None => None,
    };
    // Its page, if it brings one and it isn't built yet. Best effort: without a wasm toolchain
    // the extension still installs, and the shell says the page wasn't built rather than
    // showing an empty frame (`docs/specs/automations.md` §B3).
    if let Some(page) = page_dir(&source)? {
        let dir = source.join(page.as_str());
        if page_files(&dir) != dir && !dir.join("dist/index.html").is_file() {
            match Command::new("trunk")
                .arg("build")
                .current_dir(&dir)
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    tracing::warn!(dir = %dir.display(), %status, "could not build the extension's page")
                }
                Err(error) => {
                    tracing::warn!(%error, "no `trunk` to build the extension's page with; `cargo xtask ui` builds it")
                }
            }
        }
    }
    stage_package(&source, binary.as_deref(), dest, &item.bin)
}

/// Builds an extension's program from the checkout, and says where it is.
fn build_program(crate_name: &str, bin: &str, root: &Path) -> Result<PathBuf, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(&cargo)
        .args(["build", "-p", crate_name, "--bin", bin])
        .current_dir(root)
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build -p {crate_name} failed"));
    }
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("target"));
    let binary = target_dir.join("debug").join(bin);
    if !binary.is_file() {
        return Err(format!("built binary missing at {}", binary.display()));
    }
    Ok(binary)
}

/// The folder an extension's page lives in, from its manifest's `[[contributes.app]]`.
fn page_dir(source: &Path) -> Result<Option<irori_types::PackagePath>, String> {
    let text = fs::read_to_string(source.join("irori-extension.toml"))
        .map_err(|e| format!("cannot read the manifest in {}: {e}", source.display()))?;
    let manifest = irori_protocol::parse_manifest(&text)?;
    Ok(manifest.app().and_then(|app| {
        app.entry
            .as_str()
            .rsplit_once('/')
            .and_then(|(dir, _)| irori_types::PackagePath::try_from(dir.to_owned()).ok())
    }))
}

/// The folder of the dashboard an extension brings (`[[contributes.dashboard]]`).
fn dashboard_dir(source: &Path) -> Result<Option<irori_types::PackagePath>, String> {
    let text = fs::read_to_string(source.join("irori-extension.toml"))
        .map_err(|e| format!("cannot read the manifest in {}: {e}", source.display()))?;
    let manifest = irori_protocol::parse_manifest(&text)?;
    Ok(manifest.dashboard().map(|dashboard| dashboard.path.clone()))
}

/// Where a page's files are, in its folder in the source: `dist/` for one that `trunk` builds,
/// which its `Trunk.toml` says, and the folder itself for one that needs no build.
/// `xtask/src/package.rs` does the same.
fn page_files(page: &Path) -> PathBuf {
    if page.join("Trunk.toml").is_file() {
        page.join("dist")
    } else {
        page.to_path_buf()
    }
}

/// `hint` explains, for this call, why a source build wasn't tried (or that one was and isn't
/// an option here) — so a download failure doesn't point back at a path that was already ruled
/// out.
fn download_github(item: &Official, dest: &Path, hint: &str) -> Result<(), String> {
    let url = release_asset_url_for(item);
    install_url(&url, dest).map(|_| ()).map_err(|e| {
        format!(
            "could not download {url}: {e}. {hint}; \
             a Pi image should ship packages under /usr/share/irori/extensions."
        )
    })
}

/// The package this build shipped. The release workflow uploads every official extension's
/// tarball under the *app's* tag (`irori_types::VERSION`), whether or not the extension was also
/// released on a tag of its own, so the app's version is what finds it. `item.version` plays no
/// part in this on purpose; see the tests below. A newer release is found through the index, which
/// names its tag (`Official::release`).
fn release_asset_url_for(item: &Official) -> String {
    release_asset_url(irori_types::VERSION, env!("IRORI_TARGET"), &item.bin)
}

fn release_asset_url(version: &str, target: &str, bin: &str) -> String {
    format!("{RELEASES_URL}/v{version}/{bin}-{target}.tar.gz")
}

fn copy_package(from: &Path, dest: &Path) -> Result<(), String> {
    if !from.join("irori-extension.toml").is_file() {
        return Err(format!("{} is not an extension package", from.display()));
    }
    copy_dir(from, dest)
}

fn stage_package(
    source: &Path,
    binary: Option<&Path>,
    dest: &Path,
    bin_name: &str,
) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    fs::copy(
        source.join("irori-extension.toml"),
        dest.join("irori-extension.toml"),
    )
    .map_err(|e| e.to_string())?;
    // The files the manifest itself names — its icon and its `config_schema`. Both are
    // `PackagePath`s the author chose, not fixed names: `config.schema.json` beside the manifest
    // is only a convention, and `schemas/settings.json` is just as valid. Copying fixed names
    // instead installs a package whose manifest points at a file that isn't in it, and
    // `config_schema` then reads as `None` — to the UI, the same as an extension with no
    // settings at all. `xtask/src/package.rs` does this for release tarballs, identically.
    for path in declared_files(source)? {
        if path.overwrites_packaged_file(bin_name) {
            return Err(format!(
                "the manifest's `{path}` would replace a file the package writes itself"
            ));
        }
        let from = source.join(path.as_str());
        if !from.is_file() {
            return Err(format!(
                "the manifest declares `{path}`, which is not in {}",
                source.display()
            ));
        }
        let to = dest.join(path.as_str());
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(&from, &to).map_err(|e| e.to_string())?;
    }
    if let Some(binary) = binary {
        fs::create_dir_all(dest.join("bin")).map_err(|e| e.to_string())?;
        fs::copy(binary, dest.join("bin").join(bin_name)).map_err(|e| e.to_string())?;
    }
    // A dashboard is a folder of plain files, packed as it is.
    if let Some(dashboard) = dashboard_dir(source)? {
        let files = source.join(dashboard.as_str());
        crate::server::dashboards::packaged::check_folder(&files)
            .map_err(|why| format!("the dashboard in {}: {why}", files.display()))?;
        copy_dir(&files, &dest.join(dashboard.as_str()))?;
    }
    // A page's files go where its entry says, `<page>/`.
    if let Some(page) = page_dir(source)? {
        let files = page_files(&source.join(page.as_str()));
        if files.join("index.html").is_file() {
            copy_dir(&files, &dest.join(page.as_str()))?;
        }
    }
    Ok(())
}

/// The `icon` and `config_schema` paths an extension's manifest declares, if any. `PackagePath`
/// is what has already rejected an absolute path or one climbing out of the package, so nothing
/// this returns can name a file outside the extension's own directory.
fn declared_files(source: &Path) -> Result<Vec<irori_types::PackagePath>, String> {
    let text = fs::read_to_string(source.join("irori-extension.toml"))
        .map_err(|e| format!("cannot read the manifest in {}: {e}", source.display()))?;
    let manifest = irori_protocol::parse_manifest(&text)?;
    Ok([manifest.extension.icon, manifest.extension.config_schema]
        .into_iter()
        .flatten()
        .collect())
}

fn copy_dir(from: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(from).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let dest = dest.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &dest)?;
        } else {
            fs::copy(&from, &dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn run_captured(cmd: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("could not run {cmd}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{cmd} failed"));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{cmd} output is not UTF-8"))
}

/// Runs `cmd` with `out` as its stdout, so its whole output lands in one file rather than
/// being buffered in memory.
fn run_to_file(cmd: &str, args: &[&str], out: &Path) -> Result<(), String> {
    let file = fs::File::create(out).map_err(|e| e.to_string())?;
    let status = Command::new(cmd)
        .args(args)
        .stdout(Stdio::from(file))
        .status()
        .map_err(|e| format!("could not run {cmd}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} failed"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Each official extension's manifest, read from this checkout.
    fn manifests() -> Vec<(Official, irori_types::ExtensionManifest)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        official()
            .into_iter()
            .map(|item| {
                let path = root.join(&item.source).join("irori-extension.toml");
                let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
                    panic!("no manifest for {} at {}: {e}", item.id, path.display())
                });
                let manifest = irori_protocol::parse_manifest(&text)
                    .unwrap_or_else(|e| panic!("{}'s manifest does not parse: {e}", item.id));
                (item, manifest)
            })
            .collect()
    }

    /// The catalog is what the Extensions page knows before anything is installed, and the
    /// manifest is what the extension actually declares. They are written in two files; this is
    /// what stops `full_access` drifting from `host_shell`.
    #[test]
    fn the_catalog_says_full_access_exactly_when_the_manifest_does() {
        for (item, manifest) in manifests() {
            assert_eq!(
                item.full_access,
                manifest.permissions.full_access(),
                "{}",
                item.id
            );
            assert_eq!(item.expose, manifest.permissions.expose, "{}", item.id);
            let network: Vec<String> = manifest
                .permissions
                .network
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(item.network, network, "{}'s internet hosts", item.id);
        }
    }

    /// The page shows the catalog's words for an extension that isn't installed, and a package
    /// carries its own: they are the same three.
    #[test]
    fn the_catalog_has_the_origin_each_manifest_declares() {
        let origin = official_origin();
        assert!(
            origin.author.is_some() && origin.license.is_some() && origin.source.is_some(),
            "{origin:?}"
        );
        for (item, manifest) in manifests() {
            assert_eq!(Origin::from(&manifest.extension), origin, "{}", item.id);
        }
    }

    /// The catalog's version is what an installed copy is compared with, and the manifest's is
    /// what an installed copy reports. If they differ, an extension that was just updated is
    /// offered the same update again, or a newer package is never offered at all. Both files
    /// once said different things for Zigbee (0.2.0 and 0.3.0).
    #[test]
    fn the_catalog_has_the_version_each_manifest_declares() {
        for (item, manifest) in manifests() {
            assert_eq!(
                item.version, manifest.extension.version,
                "{}: extensions/official.toml and {}/irori-extension.toml must give the same \
                 version; raise both",
                item.id, item.source
            );
        }
    }

    /// The icon this binary shows for an extension that isn't installed is the one installing it
    /// brings, and every official extension has one: a card that changes picture on Install, or
    /// has none until then, is what this is here to stop.
    #[test]
    fn each_official_icon_is_the_one_its_package_carries() {
        for (item, manifest) in manifests() {
            let path = manifest.extension.icon.as_ref().unwrap_or_else(|| {
                panic!(
                    "{}: {}/irori-extension.toml names no icon",
                    item.id, item.source
                )
            });
            let carried = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join(&item.source)
                    .join(path.as_str()),
            )
            .unwrap_or_else(|e| panic!("{}: its icon: {e}", item.id));
            assert_eq!(
                official_icon(&item.id),
                Some(carried.as_str()),
                "{}: add it to `official_icon`, pointing at {}/{}",
                item.id,
                item.source,
                path.as_str()
            );
            assert!(carried.trim_start().starts_with("<svg"), "{}", item.id);
        }
    }

    /// An extension that only brings a dashboard is packed with no program, and only when its
    /// dashboard can be shown.
    #[test]
    fn a_dashboard_is_packed_with_no_program() {
        let root = tempfile::tempdir().expect("temp dir");
        let declares = "[[contributes.dashboard]]\npath = \"dashboard\"\n";
        let described = ("dashboard/dashboard.toml", "name = \"X\"\nbridge = 1\n");
        let source = checkout(root.path(), declares, &[described]);
        let dest = root.path().join("dest");
        let why = stage_package(&source, None, &dest, "irori-ext-x").expect_err("no page");
        assert!(why.contains("index.html"), "{why}");
        std::fs::create_dir_all(source.join("dashboard/js")).expect("mkdir");
        std::fs::write(source.join("dashboard/index.html"), "<!doctype html>").expect("write");
        std::fs::write(source.join("dashboard/js/app.js"), "1").expect("write");
        stage_package(&source, None, &dest, "irori-ext-x").expect("stages");
        for file in ["dashboard.toml", "index.html", "js/app.js"] {
            assert!(dest.join("dashboard").join(file).is_file(), "{file}");
        }
        assert!(!dest.join("bin").exists());
    }

    /// Builds a `.tar.gz` of `tree`, as the release pipeline does.
    fn tarball(tree: &Path, name: &str) -> PathBuf {
        let archive = tree.with_file_name(name);
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(tree)
            .arg(".")
            .status()
            .expect("tar is on PATH");
        assert!(status.success());
        archive
    }

    /// A source checkout with a manifest saying `declares`, and each of `files` written into it.
    fn checkout(root: &Path, declares: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let source = root.join("source");
        std::fs::create_dir_all(&source).expect("mkdir");
        std::fs::write(
            source.join("irori-extension.toml"),
            format!(
                "[extension]\nid = \"x\"\nname = \"X\"\nversion = \"0.1.0\"\n\
                 irori = \">=0.0.0\"\n{declares}"
            ),
        )
        .expect("write manifest");
        for (path, contents) in files {
            let at = source.join(path);
            if let Some(parent) = at.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(at, contents).expect("write");
        }
        source
    }

    #[test]
    fn staging_from_a_checkout_carries_the_config_schema_along_when_the_extension_has_one() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = checkout(
            root.path(),
            "config_schema = \"config.schema.json\"\n",
            &[("config.schema.json", "{}")],
        );
        let binary = root.path().join("built-binary");
        std::fs::write(&binary, "not a real elf, just bytes").expect("write binary");
        let dest = root.path().join("dest");

        stage_package(&source, Some(&binary), &dest, "irori-ext-x").expect("stages");

        assert_eq!(
            std::fs::read_to_string(dest.join("config.schema.json")).expect("read"),
            "{}"
        );
    }

    /// The manifest is copied first and the declared files after it. A schema path of
    /// `irori-extension.toml` would replace the manifest, and the installed package would no
    /// longer parse.
    #[test]
    fn staging_refuses_a_declared_file_that_would_replace_the_manifest_or_the_binary() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = checkout(
            root.path(),
            "config_schema = \"irori-extension.toml\"\n",
            &[],
        );
        let binary = root.path().join("built-binary");
        std::fs::write(&binary, "not a real elf, just bytes").expect("write binary");
        let dest = root.path().join("dest");

        let error =
            stage_package(&source, Some(&binary), &dest, "irori-ext-x").expect_err("refused");
        assert!(error.contains("would replace"), "{error}");
        let manifest =
            std::fs::read_to_string(dest.join("irori-extension.toml")).expect("still there");
        assert!(
            manifest.contains("id = \"x\""),
            "the manifest must still be the manifest:\n{manifest}"
        );
    }

    /// `config_schema` is a path the extension's author chose, not a fixed name — a manifest
    /// saying `schemas/settings.json` must get that file, at that path, or the installed package
    /// points at a schema that was never copied and its settings form never appears.
    #[test]
    fn staging_follows_wherever_the_manifest_says_the_schema_is() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = checkout(
            root.path(),
            "config_schema = \"schemas/settings.json\"\nicon = \"art/logo.svg\"\n",
            &[
                ("schemas/settings.json", "{\"title\": \"deep\"}"),
                ("art/logo.svg", "<svg/>"),
            ],
        );
        let binary = root.path().join("built-binary");
        std::fs::write(&binary, "not a real elf, just bytes").expect("write binary");
        let dest = root.path().join("dest");

        stage_package(&source, Some(&binary), &dest, "irori-ext-x").expect("stages");

        assert_eq!(
            std::fs::read_to_string(dest.join("schemas/settings.json")).expect("read"),
            "{\"title\": \"deep\"}"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("art/logo.svg")).expect("read"),
            "<svg/>"
        );
        assert!(!dest.join("config.schema.json").exists());
    }

    /// A manifest naming a file the checkout doesn't have is a broken extension, not something
    /// to install half of and let fail later as "this one just has no settings".
    #[test]
    fn staging_refuses_a_manifest_naming_a_file_that_isnt_there() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = checkout(root.path(), "config_schema = \"config.schema.json\"\n", &[]);
        let binary = root.path().join("built-binary");
        std::fs::write(&binary, "not a real elf, just bytes").expect("write binary");

        let refused = stage_package(
            &source,
            Some(&binary),
            &root.path().join("dest"),
            "irori-ext-x",
        )
        .expect_err("no such file");
        assert!(refused.contains("config.schema.json"), "{refused}");
    }

    #[test]
    fn staging_from_a_checkout_is_fine_without_a_config_schema() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = checkout(root.path(), "", &[]);
        let binary = root.path().join("built-binary");
        std::fs::write(&binary, "not a real elf, just bytes").expect("write binary");
        let dest = root.path().join("dest");

        stage_package(&source, Some(&binary), &dest, "irori-ext-x").expect("stages");

        assert!(!dest.join("config.schema.json").exists());
    }

    #[test]
    fn a_missing_command_is_not_runnable() {
        assert!(!command_runs("irori-packages-test-no-such-command"));
    }

    #[test]
    fn the_release_url_has_the_expected_shape() {
        let url = release_asset_url("0.4.2", "aarch64-apple-darwin", "irori-ext-demo");
        assert_eq!(
            url,
            "https://github.com/nicosandller/irori_os/releases/download/\
             v0.4.2/irori-ext-demo-aarch64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn the_release_url_selection_ignores_the_items_own_version() {
        // Regression test for the actual bug, not just the formatter: this used to take
        // `item.version` (the extension's own, rarely-bumped declared version) instead of the
        // app's, silently downloading a stale release. A fixture whose declared version differs
        // from the app's own catches a revert to `item.version` that a test only calling
        // `release_asset_url` directly, with no `Official` in the picture, wouldn't.
        let item = Official {
            id: ExtensionId::try_from("demo").expect("a valid id"),
            name: Name::try_from("Demo").expect("a valid name"),
            category: "demo".to_owned(),
            description: String::new(),
            version: Version::try_from("9.9.9").expect("a valid version"),
            source: "extensions/demo".to_owned(),
            crate_name: Some("irori-protocol-demo".to_owned()),
            bin: "irori-ext-demo".to_owned(),
            full_access: false,
            expose: false,
            network: Vec::new(),
            release: None,
        };
        let url = release_asset_url_for(&item);
        assert!(
            url.contains(&format!("/v{}/", irori_types::VERSION)),
            "expected the app's own version ({}) in {url}",
            irori_types::VERSION
        );
        assert!(
            !url.contains("v9.9.9"),
            "item.version should play no part in {url}"
        );
    }

    /// A stand-in for the release host: answers each path in `files` with its bytes, and every
    /// other with 404. Answers with its address.
    pub(crate) fn release_host(files: Vec<(String, Vec<u8>)>) -> String {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = String::new();
                let mut lines = BufReader::new(&stream);
                let _ = lines.read_line(&mut request);
                let mut header = String::new();
                while lines.read_line(&mut header).is_ok_and(|read| read > 2) {
                    header.clear();
                }
                let path = request.split(' ').nth(1).unwrap_or_default();
                let found = files.iter().find(|(name, _)| name == path);
                let (status, body) = match found {
                    Some((_, body)) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &b"Not Found"[..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        base
    }

    /// A release of the TP-Link extension on a stand-in host, and the catalog entry that points
    /// at it, with `sha256` as its published checksum or else the right one.
    fn released(sha256: Option<String>) -> (String, Official) {
        let tree = tempfile::tempdir().expect("temp dir");
        let package = tree.path().join("package");
        std::fs::create_dir_all(&package).expect("mkdir");
        std::fs::write(package.join("irori-extension.toml"), "released").expect("write");
        let bytes = std::fs::read(tarball(&package, "package.tar.gz")).expect("the package");
        released_as(bytes, sha256)
    }

    /// The same, for a release whose archive is `bytes`.
    fn released_as(bytes: Vec<u8>, sha256: Option<String>) -> (String, Official) {
        let mut item = official()
            .into_iter()
            .find(|item| item.id.as_str() == "tplink")
            .expect("in the catalog");
        item.release = Some(Download {
            tag: "ext-tplink-v9.0.0".into(),
            file: "irori-ext-tplink-x.tar.gz".into(),
            sha256: sha256.unwrap_or_else(|| crate::self_update::sha256(&bytes)),
        });
        let path = "/ext-tplink-v9.0.0/irori-ext-tplink-x.tar.gz".to_owned();
        (release_host(vec![(path, bytes)]), item)
    }

    /// What `install_official` left in its folder, or why it failed. The version this build
    /// shipped is a package whose manifest says `shipped`.
    fn installed(base: &str, item: &Official, updating: bool) -> Result<String, String> {
        let dest = tempfile::tempdir().expect("temp dir");
        let shipped = |_: &Official, dest: &Path| {
            assert!(
                std::fs::read_dir(dest).expect("a folder").next().is_none(),
                "nothing of the failed download is left"
            );
            std::fs::write(dest.join("irori-extension.toml"), "shipped").map_err(|e| e.to_string())
        };
        install_official_from(base, item, dest.path(), updating, shipped)?;
        assert!(dest.path().join(OFFICIAL_MARK).is_file());
        assert!(!dest.path().join("download.tar.gz").exists());
        std::fs::read_to_string(dest.path().join("irori-extension.toml")).map_err(|e| e.to_string())
    }

    #[test]
    fn a_newer_release_is_installed_from_its_own_tag() {
        let (base, item) = released(None);
        assert_eq!(installed(&base, &item, false).as_deref(), Ok("released"));
        assert_eq!(installed(&base, &item, true).as_deref(), Ok("released"));
    }

    #[test]
    fn a_release_that_does_not_match_its_checksum_is_not_installed() {
        let (base, item) = released(Some("0".repeat(64)));
        let why = installed(&base, &item, true).expect_err("refused");
        assert!(why.contains("does not match"), "{why}");
        assert_eq!(installed(&base, &item, false).as_deref(), Ok("shipped"));
    }

    #[test]
    fn an_install_that_falls_back_keeps_nothing_of_a_release_unpacked_partway() {
        let tree = tempfile::tempdir().expect("temp dir");
        let package = tree.path().join("package");
        std::fs::create_dir_all(&package).expect("mkdir");
        std::fs::write(package.join("only-in-the-release"), "x").expect("write");
        std::fs::write(tree.path().join("outside"), "x").expect("write");
        let archive = tree.path().join("package.tar.gz");
        // The first member is written before the second is refused.
        let status = Command::new("tar")
            .arg("-czPf")
            .arg(&archive)
            .arg("-C")
            .arg(&package)
            .args(["only-in-the-release", "../outside"])
            .status()
            .expect("tar is on PATH");
        assert!(status.success());
        let (base, item) = released_as(std::fs::read(&archive).expect("the package"), None);
        let why = installed(&base, &item, true).expect_err("refused");
        assert!(why.contains("suspicious"), "{why}");
        assert_eq!(installed(&base, &item, false).as_deref(), Ok("shipped"));
    }

    /// An update that fell back would replace the installed version with an older one.
    #[test]
    fn without_the_release_an_install_falls_back_and_an_update_fails() {
        let (_, item) = released(None);
        let empty = release_host(Vec::new());
        assert_eq!(installed(&empty, &item, false).as_deref(), Ok("shipped"));
        let why = installed(&empty, &item, true).expect_err("refused");
        assert!(why.contains("ext-tplink-v9.0.0"), "{why}");
    }

    #[test]
    fn a_development_build_is_not_a_release() {
        assert!(!release_build("0.7.0-dev", "abc1234"));
        assert!(!release_build(irori_types::VERSION, "abc1234-modified"));
    }

    #[test]
    fn a_tagged_pre_release_is_a_release() {
        assert!(release_build("0.7.0-beta.1", "abc1234"));
    }

    #[test]
    fn a_clean_build_at_a_release_tag_is_a_release() {
        assert!(release_build("0.4.1", "abc1234"));
    }

    #[test]
    fn a_release_tag_with_local_edits_is_not_a_release() {
        // Otherwise a checkout with real changes, built at a tag, would quietly install the
        // stale unmodified GitHub asset instead of what's actually on disk.
        assert!(!release_build("0.4.1", "abc1234-modified"));
    }

    #[test]
    fn a_real_command_is_runnable() {
        // `true` ignores `--version` and just exits 0, the same shape a real `cargo --version`
        // would take — this is standing in for "cargo is on PATH", not testing cargo itself.
        assert!(command_runs("true"));
    }

    #[test]
    fn a_normal_archive_extracts_flat_onto_dest() {
        let tree = tempfile::tempdir().expect("a temp dir");
        let dest = tree.path().join("dest");
        let pkg = tree.path().join("pkg");
        std::fs::create_dir_all(pkg.join("bin")).expect("the pkg dir");
        std::fs::write(pkg.join("irori-extension.toml"), "[extension]\n").expect("the manifest");
        std::fs::write(pkg.join("bin/demo"), "elf-bytes").expect("the binary");
        let archive = tarball(&pkg, "pkg.tar.gz");

        install_archive(&archive, &dest).expect("a clean archive installs");

        assert_eq!(
            std::fs::read_to_string(dest.join("irori-extension.toml"))
                .expect("the manifest is extracted"),
            "[extension]\n"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("bin/demo")).expect("the binary is extracted"),
            "elf-bytes"
        );
    }

    #[test]
    fn an_executable_member_keeps_its_exec_bit() {
        let tree = tempfile::tempdir().expect("a temp dir");
        let dest = tree.path().join("dest");
        let pkg = tree.path().join("pkg");
        std::fs::create_dir_all(pkg.join("bin")).expect("the pkg dir");
        std::fs::write(pkg.join("bin/demo"), "elf-bytes").expect("the binary");
        std::fs::set_permissions(pkg.join("bin/demo"), PermissionsExt::from_mode(0o755))
            .expect("the binary is marked executable");
        std::fs::write(pkg.join("irori-extension.toml"), "[extension]\n").expect("the manifest");
        let archive = tarball(&pkg, "pkg.tar.gz");

        install_archive(&archive, &dest).expect("a clean archive installs");

        let mode = std::fs::metadata(dest.join("bin/demo"))
            .expect("the binary is extracted")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "bin/demo must stay executable");
        let manifest = std::fs::metadata(dest.join("irori-extension.toml"))
            .expect("the manifest is extracted")
            .permissions()
            .mode();
        assert_eq!(manifest & 0o777, 0o644, "the manifest stays a plain file");
    }

    /// `tar -czf package.tar.gz irori-extension.toml bin` names its members without the `./` that
    /// the release pipeline's archives have. The program in one has to be able to start too.
    #[test]
    fn an_executable_member_named_without_a_leading_dot_keeps_its_exec_bit() {
        let tree = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir_all(tree.path().join("bin")).expect("the package's folder");
        let program = tree.path().join("bin/demo");
        std::fs::write(&program, "elf-bytes").expect("the binary");
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).expect("executable");
        let archive = tree.path().join("package.tar.gz");
        let made = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(tree.path())
            .arg("bin/demo")
            .status()
            .expect("tar is on PATH");
        assert!(made.success());
        let dest = tree.path().join("dest");
        std::fs::create_dir_all(&dest).expect("the destination");

        install_archive(&archive, &dest).expect("a clean archive installs");

        let mode = std::fs::metadata(dest.join("bin/demo"))
            .expect("the binary is extracted")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    /// Nothing is unpacked from a package that is another one than was reviewed, and a much larger
    /// one is not even downloaded to its end. The reviewed one is marked, and an archive that
    /// brings the mark itself is not.
    #[test]
    fn only_the_reviewed_package_is_installed_from_the_list() {
        use std::io::{BufRead as _, Write as _};
        let tree = tempfile::tempdir().expect("a temp dir");
        let package = tree.path().join("package");
        std::fs::create_dir_all(&package).expect("the package's folder");
        std::fs::write(package.join("irori-extension.toml"), "reviewed").expect("written");
        std::fs::write(package.join(LISTED_MARK), "").expect("written");
        let bytes = std::fs::read(tarball(&package, "package.tar.gz")).expect("the package");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let served = bytes.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut lines = std::io::BufReader::new(&stream).lines();
                let first = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines
                    .next()
                    .is_some_and(|line| line.is_ok_and(|l| !l.is_empty()))
                {}
                // No length is given, and `/endless` doesn't stop until nobody reads it.
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&served);
                while first.contains("/endless") && stream.write_all(&[0; 4096]).is_ok() {}
            }
        });
        let archive = tree.path().join("reference");
        std::fs::write(&archive, &bytes).expect("written");
        let sum = digest(&archive).expect("its SHA-256");
        let size = bytes.len() as u64;
        let dest = |name: &str| tree.path().join(name);

        for (name, path, sum, size, said) in [
            ("a", "package", "0".repeat(64), size, "SHA-256"),
            ("b", "package", sum.clone(), size + 1, "smaller"),
            ("c", "package", sum.clone(), size - 1, "larger"),
            ("d", "endless", sum.clone(), size, "larger"),
        ] {
            let why =
                install_listed(&format!("{base}/{path}"), &sum, size, &dest(name)).expect_err(said);
            assert!(why.contains(said), "{why}");
            assert!(!dest(name).join("irori-extension.toml").exists(), "{said}");
        }

        install_listed(&format!("{base}/package"), &sum, size, &dest("example")).expect("reviewed");
        let id = ExtensionId::try_from("example").expect("an id");
        assert!(is_listed_install(tree.path(), &id));

        install_url(&format!("{base}/package"), &dest("other")).expect("by its address");
        let other = ExtensionId::try_from("other").expect("an id");
        assert!(dest("other").join("irori-extension.toml").exists());
        assert!(!is_listed_install(tree.path(), &other));
    }

    /// A link's line in the listing ends with its target's name. Its own `rwxrwxrwx` must not
    /// become the program's, and neither may write access an archive gives to everyone.
    #[test]
    fn no_other_account_can_write_to_an_installed_program() {
        for (mode, link) in [(0o755, true), (0o777, false)] {
            let tree = tempfile::tempdir().expect("a temp dir");
            std::fs::create_dir_all(tree.path().join("bin")).expect("the package's folder");
            let program = tree.path().join("bin/demo");
            std::fs::write(&program, "elf-bytes").expect("the binary");
            std::fs::set_permissions(&program, PermissionsExt::from_mode(mode)).expect("mode");
            symlink("bin/demo", tree.path().join("run")).expect("a link");
            let archive = tree.path().join("package.tar.gz");
            let mut tar = Command::new("tar");
            tar.arg("-czf").arg(&archive).arg("-C").arg(tree.path());
            tar.arg("bin/demo");
            if link {
                tar.arg("run");
            }
            assert!(tar.status().expect("tar is on PATH").success());
            let dest = tree.path().join("dest");
            std::fs::create_dir_all(&dest).expect("the destination");

            install_archive(&archive, &dest).expect("it installs");

            let installed = std::fs::metadata(dest.join("bin/demo")).expect("extracted");
            assert_eq!(installed.permissions().mode() & 0o777, 0o755, "{mode:o}");
        }
    }

    /// A package is the catalog's because an official install put it there, not because of the
    /// id its manifest gives it: one fetched from a URL that calls itself `automations`, and
    /// carries the mark in its archive, is not.
    #[test]
    fn only_an_official_install_is_trusted_with_regular_users() {
        let packages = tempfile::tempdir().expect("temp dir");
        let automations = ExtensionId::try_from("automations").expect("an id");
        let somebody_elses = ExtensionId::try_from("zq_somebody_elses").expect("an id");
        // Not installed at all, and installed by anything but an official install.
        assert!(!is_official_install(packages.path(), &automations));
        std::fs::create_dir_all(packages.path().join("automations")).expect("mkdir");
        assert!(!is_official_install(packages.path(), &automations));

        // A tarball that carries the mark is unpacked without it.
        let tree = tempfile::tempdir().expect("temp dir");
        std::fs::write(tree.path().join(OFFICIAL_MARK), "automations").expect("write");
        std::fs::write(tree.path().join("irori-extension.toml"), "x").expect("write");
        let archive = tarball(tree.path(), "forged.tar.gz");
        let dest = packages.path().join("automations");
        install_archive(&archive, &dest).expect("unpacks");
        assert!(dest.join("irori-extension.toml").is_file());
        assert!(
            !dest.join(OFFICIAL_MARK).exists(),
            "an archive cannot say it"
        );
        assert!(!is_official_install(packages.path(), &automations));

        // Nor in another spelling, which on a Mac is the same file.
        for (name, unpacks) in [
            (".IRORI-Official", true),
            (".irori-o\u{fb03}cial", !cfg!(target_os = "macos")),
        ] {
            let tree = tempfile::tempdir().expect("temp dir");
            std::fs::write(tree.path().join(name), "automations").expect("write");
            std::fs::write(tree.path().join("irori-extension.toml"), "x").expect("write");
            let archive = tarball(tree.path(), "respelled.tar.gz");
            let dest = tempfile::tempdir().expect("temp dir");
            let unpacked = install_archive(&archive, dest.path());
            // A case-sensitive volume on a Mac unpacks both, as Linux does.
            assert!(
                unpacked.is_err() || !dest.path().join(OFFICIAL_MARK).exists(),
                "{name}"
            );
            if unpacks {
                unpacked.expect("unpacks");
            }
        }

        // An official install does.
        std::fs::write(dest.join(OFFICIAL_MARK), "automations").expect("write");
        assert!(is_official_install(packages.path(), &automations));
        // And an id the catalog doesn't have never is, whatever is in its folder.
        std::fs::create_dir_all(packages.path().join("zq_somebody_elses")).expect("mkdir");
        std::fs::write(
            packages
                .path()
                .join("zq_somebody_elses")
                .join(OFFICIAL_MARK),
            "x",
        )
        .expect("write");
        assert!(!is_official_install(packages.path(), &somebody_elses));
    }

    #[test]
    fn tar_mode_reads_the_mode_off_a_verbose_line() {
        for (line, expect) in [
            (
                "-rwxr-xr-x  0 izitooi izitooi 850736 Sep 19 22:00 ./bin/demo",
                0o755,
            ),
            (
                "-rw-r--r--  0 izitooi izitooi 427 Sep 18 21:52 ./irori-extension.toml",
                0o644,
            ),
            ("drwxr-xr-x  0 izitooi izitooi 0 Sep 19 22:00 ./bin/", 0o755),
        ] {
            let got = tar_mode(line).expect("a verbose line names a mode");
            assert_eq!(got & 0o7777, expect, "parsing {line}");
        }
        for junk in [
            "",
            "not-a-mode",
            "??rw-r--r--  0 izitooi izitooi 1 Jan 1 00:00 ./fx",
        ] {
            assert_eq!(tar_mode(junk), None, "no mode in {junk:?}");
        }
    }

    #[test]
    fn a_symlink_member_stays_a_file_inside_dest() {
        let tree = tempfile::tempdir().expect("a temp dir");
        let dest = tree.path().join("dest");
        let pkg = tree.path().join("pkg");
        std::fs::create_dir_all(&pkg).expect("the pkg dir");
        let outside = tree.path().join("outside");
        std::fs::write(&outside, "secret").expect("the outside file");
        symlink("../outside", pkg.join("evil")).expect("a fake link in the pkg");
        std::fs::write(pkg.join("ok"), "fine").expect("a normal file");
        let archive = tarball(&pkg, "pkg.tar.gz");

        install_archive(&archive, &dest).expect("a link is neutralized, not followed");

        let evil = dest.join("evil");
        let meta = std::fs::symlink_metadata(&evil).expect("the extracted evil entry");
        assert!(
            meta.is_file(),
            "an archive link must not be recreated as a link"
        );
        assert!(!meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(dest.join("ok")).expect("ok is extracted"),
            "fine"
        );
    }

    #[test]
    fn a_dot_dot_member_is_refused() {
        for bad in [
            "../outside/x",
            "/etc/passwd",
            "a/../b",
            "a/./b",
            "--to-command=sh",
            "--checkpoint-action=exec=sh",
        ] {
            let err = checked_member(bad)
                .expect_err("the member must be refused")
                .contains("suspicious");
            assert!(err, "{bad} must be refused");
        }
        assert_eq!(
            checked_member("./bin/demo").expect("a ./ prefix is fine"),
            "bin/demo"
        );
        assert_eq!(
            checked_member("irori-extension.toml").expect("a plain name is fine"),
            "irori-extension.toml"
        );
        assert_eq!(checked_member("x/").expect("a trailing slash is fine"), "x");
        assert_eq!(checked_member("./").expect("the archive root is fine"), "");
    }
}
