//! The reviewed list of extensions from other authors (`extensions/community.toml`), and
//! installing from it (`docs/specs/extensions.md` §3.1).
//!
//! It is separate from the official catalog on purpose. Being listed gives an extension nothing
//! but a place on the Extensions page: it is not marked official, not trusted with regular users,
//! not updated by an automation and not reinstalled by a restore.
//!
//! An entry names one version, everything that version may access, and the SHA-256 and size of
//! each package.
//! What was reviewed is therefore what is installed: a package that has changed since, or whose
//! manifest asks for more than its entry says, is refused. Such an install leaves a mark in the
//! package (`packages::is_listed_install`): the id and the author in a package prove nothing.
//!
//! The list in use is the one on the main branch, so an entry can be added or taken off without a
//! release of Irori. It is read with the look for a newer Irori, and before an install, which does
//! not go ahead without it: the entry may have been taken off for a reason. The last good copy is
//! kept in the data folder, and the list this build shipped is used until there is one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use irori_types::{
    Author, CoreRequirement, Description, ExtensionId, ExtensionManifest, LicenseExpression, Name,
    Permissions, SourceUrl, Version, WithoutSignIn,
};
use serde::Deserialize;

use crate::extension_index::Tried;

const LIST: &str = include_str!("../../../extensions/community.toml");

/// The list as it is now. A build can be pointed at another address, to test this without changing
/// the real list. It is read when Irori is compiled and not when it runs, as
/// [`crate::packages::RELEASES_URL`] is.
const URL: &str = match option_env!("IRORI_COMMUNITY_LIST_URL") {
    Some(url) => url,
    None => "https://raw.githubusercontent.com/irori-org/irori_os/main/extensions/community.toml",
};

const WHAT: &str = "The list of extensions from other authors";

/// The one layout of the list this build can read. A file without it is not the list. Every
/// released Irori reads the same file, so a new layout needs a file of its own.
const FORMAT: i64 = 1;

/// The last good copy, in the data folder. A backup leaves it out, and a restore never takes one.
pub const FILE: &str = "community-list.toml";

/// How old a read may be for an install to go by it. GitHub answers with a copy up to five
/// minutes old anyway.
const LATELY: Duration = Duration::from_secs(5 * 60);

static TRIED: Tried = Tried::new();

/// The list as last read, or `None` while it is the one this build shipped.
static CURRENT: RwLock<Option<Read>> = RwLock::new(None);

/// The ids no entry can have: the official extensions', and those of Irori's own parts.
static NOT_FOR_ENTRIES: LazyLock<BTreeSet<ExtensionId>> = LazyLock::new(|| {
    let official = crate::packages::official().into_iter().map(|item| item.id);
    let builtins = crate::builtins().unwrap_or_default().into_iter();
    let reserved = ExtensionId::RESERVED.into_iter();
    official
        .chain(builtins.map(|builtin| builtin.manifest.extension.id))
        .chain(reserved.filter_map(|id| ExtensionId::try_from(id).ok()))
        .collect()
});

/// Where the last good copy is kept. Unset in a process that never opens a home.
static KEPT: OnceLock<PathBuf> = OnceLock::new();

/// Reads the list from this file instead, to try an entry before proposing it.
const LIST_FILE: &str = "IRORI_COMMUNITY_LIST";

/// The build target packages are chosen by.
pub const TARGET: &str = env!("IRORI_TARGET");

/// What a list says.
#[derive(Debug, Clone, Default)]
struct Read {
    /// The entries that can be used, in the file's order.
    entries: Vec<Listed>,
    /// What is wrong with the others.
    problems: Vec<String>,
    /// The id of every entry, also of one that can't be used.
    ids: BTreeSet<String>,
}

/// One extension from another author. A field this Irori does not know is ignored, so a newer
/// list can still be read.
#[derive(Debug, Clone, Deserialize)]
pub struct Listed {
    pub id: ExtensionId,
    pub name: Name,
    pub author: Author,
    pub license: LicenseExpression,
    /// The address of its repository.
    pub source: SourceUrl,
    /// The page that lists its releases.
    pub releases: SourceUrl,
    pub category: String,
    pub description: Description,
    /// The version that was reviewed, and the only one Install fetches.
    pub version: Version,
    pub irori: CoreRequirement,
    /// Everything it may access, as the `[permissions]` of its manifest. A package that asks for
    /// more is refused. Unlike elsewhere, a field this Irori does not know makes the entry
    /// unusable: Irori could not tell a person about it.
    pub permissions: Permissions,
    /// What it opens to people who have not signed in. Compared and shown like `permissions`, and
    /// an unknown field makes the entry unusable in the same way.
    #[serde(default)]
    pub without_sign_in: WithoutSignIn,
    /// The package's address, with `{version}` and `{target}` filled in at install.
    package: String,
    /// The package for each target it is built for.
    packages: BTreeMap<String, Package>,
}

#[derive(Debug, Clone, Deserialize)]
struct Package {
    sha256: String,
    /// In bytes. A download is stopped when it is larger.
    size: u64,
}

impl Listed {
    fn check(&self) -> Result<(), String> {
        if !self.package.starts_with("https://")
            || self
                .package
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("`package` must be an https:// address".into());
        }
        self.permissions.validate().map_err(|e| e.to_string())?;
        self.without_sign_in.validate().map_err(|e| e.to_string())?;
        if self.packages.is_empty() {
            return Err("`packages` names no package".into());
        }
        if self.packages.len() > 1 && !self.package.contains("{target}") {
            return Err("`package` needs `{target}`: it is built for more than one".into());
        }
        for (target, Package { sha256: sum, size }) in &self.packages {
            if *size == 0 {
                return Err(format!("the size for {target} must be its size in bytes"));
            }
            let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
            if sum.len() != 64 || !sum.chars().all(hex) {
                return Err(format!(
                    "the SHA-256 for {target} must be 64 lowercase hexadecimal digits"
                ));
            }
        }
        Ok(())
    }

    /// Why this Irori can't install it, when it can't.
    pub fn unavailable(&self) -> Option<String> {
        self.unavailable_on(TARGET, irori_types::VERSION)
    }

    fn unavailable_on(&self, target: &str, core: &str) -> Option<String> {
        let running = Version::try_from(core.to_owned()).ok()?;
        if !self.irori.matches(&running) {
            return Some(format!("Requires Irori {}; this is {core}.", self.irori));
        }
        (!self.packages.contains_key(target))
            .then(|| format!("There is no package for this machine ({target})."))
    }

    fn package_for(&self, target: &str) -> String {
        self.package
            .replace("{version}", self.version.as_str())
            .replace("{target}", target)
    }

    /// Refuses a package whose manifest isn't what was reviewed. Approving full access does not
    /// get past this: what a person approved is what the entry said.
    pub fn matches(&self, manifest: &ExtensionManifest) -> Result<(), String> {
        let version = &manifest.extension.version;
        let more = manifest.permissions.beyond(&self.permissions);
        let open = manifest.without_sign_in().beyond(&self.without_sign_in);
        let differs = if version != &self.version {
            Some(format!("its version is {version}."))
        } else if !more.is_empty() {
            Some(format!("it also asks for {}.", more.join("; ")))
        } else {
            (!open.is_empty()).then(|| format!("its entry does not say this: {}", open.join(" ")))
        };
        match differs {
            Some(how) => Err(format!(
                "the package of `{}` is not the one that was reviewed: {how} It was not installed.",
                self.id
            )),
            None => Ok(()),
        }
    }
}

/// Every listed extension, in the file's order.
pub fn listed() -> Vec<Listed> {
    current().map_or_else(|_| Vec::new(), |read| read.entries)
}

/// Those of `ids` that the list no longer has. An entry that this Irori can't use is still there,
/// and nothing is known of a list that can't be read.
pub fn taken_off(ids: impl IntoIterator<Item = ExtensionId>) -> BTreeSet<ExtensionId> {
    let Ok(read) = current() else {
        return BTreeSet::new();
    };
    ids.into_iter()
        .filter(|id| !read.ids.contains(id.as_str()))
        .collect()
}

fn current() -> Result<Read, String> {
    if let Some(path) = std::env::var_os(LIST_FILE) {
        return read_file(Path::new(&path));
    }
    let current = CURRENT.read().unwrap_or_else(PoisonError::into_inner);
    match &*current {
        Some(read) => Ok(read.clone()),
        None => parse(LIST),
    }
}

fn read_file(path: &Path) -> Result<Read, String> {
    parse(&std::fs::read_to_string(path).map_err(|error| error.to_string())?)
}

/// Takes up the copy kept in `data`, and keeps later ones there. Logs what is wrong with
/// `IRORI_COMMUNITY_LIST`: whoever tries an entry has to be told why it is not shown.
pub fn open(data: &Path) {
    if let Some(path) = std::env::var_os(LIST_FILE) {
        let problems =
            read_file(Path::new(&path)).map_or_else(|why| vec![why], |read| read.problems);
        for problem in problems {
            tracing::warn!("{LIST_FILE}: {problem}");
        }
    }
    let path = data.join(FILE);
    if reads_current()
        && let Some(read) = kept(&path, crate::build_info::BUILT_AT)
    {
        set(read);
    }
    let _ = KEPT.set(path);
}

/// The copy at `path`, unless this build is later and so may have shipped a later one.
fn kept(path: &Path, built_at: &str) -> Option<Read> {
    let saved = std::fs::metadata(path)
        .and_then(|file| file.modified())
        .ok()?;
    let built = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M UTC", built_at)
        .and_then(|at| at.to_zoned(jiff::tz::TimeZone::UTC))
        .ok()?;
    if saved < SystemTime::from(built) {
        return None;
    }
    match read_file(path) {
        Ok(read) => Some(read),
        Err(why) => {
            tracing::warn!(path = %path.display(), "{WHAT}: {why}");
            None
        }
    }
}

fn set(read: Read) {
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(read);
}

/// Whether the list on the main branch is the one to use. A development build uses its own, and
/// so does one that was given a file.
fn reads_current() -> bool {
    crate::packages::is_distributed_release() && std::env::var_os(LIST_FILE).is_none()
}

/// Downloads the list and keeps it. A failure changes nothing: the one from before stays.
pub async fn refresh() -> Result<(), String> {
    if !reads_current() {
        return Ok(());
    }
    let read = fetch(URL).await;
    TRIED.now(read.is_ok());
    let (read, bytes) = read?;
    set(read);
    // The entry is in use either way, so an install doesn't stop for this.
    if let Some(path) = KEPT.get()
        && let Err(error) = crate::extension_index::keep(path, &bytes)
    {
        tracing::warn!(path = %path.display(), "{WHAT} could not be saved: {error}.");
    }
    Ok(())
}

async fn fetch(url: &str) -> Result<(Read, Vec<u8>), String> {
    let bytes = crate::extension_index::fetch(url, WHAT).await?;
    let text = std::str::from_utf8(&bytes).map_err(|error| format!("{WHAT}: {error}."))?;
    let read = parse(text).map_err(|why| format!("{WHAT}: {why}."))?;
    // An entry for a later Irori is one of these, so they are no warning.
    for problem in &read.problems {
        tracing::debug!("{WHAT}: {problem}");
    }
    Ok((read, bytes))
}

/// What a person was shown of an entry before they said yes. What is `None` was not said, and is
/// taken from the list this process had when they asked.
#[derive(Debug, Default)]
pub struct Shown {
    pub version: Option<Version>,
    pub permissions: Option<Permissions>,
    pub without_sign_in: Option<WithoutSignIn>,
}

/// The entry to install for somebody who asked for `before`. The current list decides, and is read
/// first unless that was done just now. A failure is not remembered: whoever tries again has
/// perhaps put the connection right.
pub async fn for_install(before: Listed, shown: Shown) -> Result<Listed, String> {
    if TRIED.lately(LATELY) != Some(true) {
        refresh().await.map_err(|why| {
            tracing::warn!("{why}");
            format!(
                "{why} Irori cannot tell whether `{}` is still on it, so it was not installed. \
                 Check the internet connection and try again.",
                before.id
            )
        })?;
    }
    let now = listed_by_id(&before.id);
    still_as_shown(&before, now, &shown)
}

fn still_as_shown(before: &Listed, now: Option<Listed>, shown: &Shown) -> Result<Listed, String> {
    let Some(now) = now else {
        return Err(format!(
            "`{}` was taken off the list of extensions from other authors.",
            before.id
        ));
    };
    if now.version != *shown.version.as_ref().unwrap_or(&before.version) {
        return Err(format!(
            "`{}` {} is available now. Check it on the Extensions page and try again.",
            now.id, now.version
        ));
    }
    let permissions = shown.permissions.as_ref().unwrap_or(&before.permissions);
    let more = now.permissions.beyond(permissions);
    if !more.is_empty() {
        return Err(format!(
            "The list now says that `{}` also asks for {}. Check it on the Extensions page and \
             try again.",
            now.id,
            more.join("; ")
        ));
    }
    let open = shown.without_sign_in.as_ref();
    let more = now
        .without_sign_in
        .beyond(open.unwrap_or(&before.without_sign_in));
    if !more.is_empty() {
        return Err(format!(
            "The list now says more about `{}`: {} Check it on the Extensions page and try again.",
            now.id,
            more.join(" ")
        ));
    }
    Ok(now)
}

pub fn listed_by_id(id: &ExtensionId) -> Option<Listed> {
    listed().into_iter().find(|item| &item.id == id)
}

/// The entries of a list that can be used, and what is wrong with the others. One bad entry does
/// not hide the rest. An error says that `text` is not a list this Irori can read.
fn parse(text: &str) -> Result<Read, String> {
    let mut file: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
    match file.get("format").and_then(toml::Value::as_integer) {
        Some(FORMAT) => {}
        Some(other) => {
            return Err(format!(
                "it has format {other}, and this Irori reads {FORMAT}"
            ));
        }
        None => return Err("it does not say `format`".into()),
    }
    let items = match file.remove("extension") {
        Some(toml::Value::Array(items)) => items,
        Some(_) => return Err("`extension` is not a list".into()),
        None => return Ok(Read::default()),
    };
    let mut taken = NOT_FOR_ENTRIES.clone();
    let mut entries = Vec::new();
    let mut problems = Vec::new();
    let mut ids = BTreeSet::new();
    for (index, item) in items.into_iter().enumerate() {
        ids.extend(item.get("id").and_then(|id| id.as_str()).map(str::to_owned));
        let read = item
            .try_into::<Listed>()
            .map_err(|e| format!("entry {}: {e}", index + 1))
            .and_then(|entry| match entry.check() {
                Ok(()) => Ok(entry),
                Err(why) => Err(format!("`{}`: {why}", entry.id)),
            });
        match read {
            Ok(entry) if taken.insert(entry.id.clone()) => entries.push(entry),
            Ok(entry) => problems.push(format!("`{}`: the id is taken", entry.id)),
            Err(why) => problems.push(why),
        }
    }
    Ok(Read {
        entries,
        problems,
        ids,
    })
}

/// Downloads a listed extension's package into `dest`, checking it before unpacking anything.
pub fn install(item: &Listed, dest: &Path) -> Result<(), String> {
    let expected = item
        .packages
        .get(TARGET)
        .ok_or_else(|| format!("there is no package for this machine ({TARGET})"))?;
    let url = item.package_for(TARGET);
    crate::packages::install_listed(&url, &expected.sha256, expected.size, dest)
        .map_err(|e| format!("could not install {url}: {e}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A list with one valid entry that has a package for this machine.
    pub(crate) fn example(changes: &[(&str, &str)]) -> String {
        let mut text = format!(
            r#"
            [[extension]]
            id = "example"
            name = "Example"
            author = "Example Author"
            license = "Apache-2.0"
            source = "https://example.com/irori-example"
            releases = "https://example.com/irori-example/releases"
            category = "protocol"
            description = "Example devices."
            version = "0.2.0"
            irori = ">=0.1.0"
            package = "https://example.com/v{{version}}/example-{{target}}.tar.gz"
            [extension.permissions]
            network = ["api.example.com"]
            [extension.packages.{TARGET}]
            sha256 = "{}"
            size = 1000
            "#,
            "a".repeat(64)
        );
        for (from, to) in changes {
            assert!(text.contains(from), "{from}");
            text = text.replace(from, to);
        }
        text
    }

    impl Listed {
        /// The same entry for the package in `file`, which `url` serves.
        pub(crate) fn at(mut self, url: &str, file: &Path) -> Self {
            use sha2::{Digest as _, Sha256};
            let bytes = std::fs::read(file).expect("the package");
            let sum = Sha256::digest(&bytes);
            let package = self.packages.get_mut(TARGET).expect("for this machine");
            package.sha256 = sum.iter().map(|byte| format!("{byte:02x}")).collect();
            package.size = bytes.len() as u64;
            self.package = url.to_owned();
            self
        }
    }

    /// What is read from a list of these entries.
    fn list(entries: &[String]) -> (Vec<Listed>, Vec<String>) {
        let read = parse(&format!("format = 1\n{}", entries.join("\n"))).expect("a list");
        (read.entries, read.problems)
    }

    pub(crate) fn one(changes: &[(&str, &str)]) -> Listed {
        let (mut entries, problems) = list(&[example(changes)]);
        assert!(problems.is_empty(), "{problems:?}");
        entries.remove(0)
    }

    fn manifest(version: &str, permissions: &str) -> ExtensionManifest {
        irori_protocol::parse_manifest(&format!(
            r#"
            [extension]
            id = "example"
            name = "Example"
            version = "{version}"
            irori = ">=1.10.0"
            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["switch"]
            run = {{ command = "bin/example" }}
            [permissions]
            {permissions}
            "#
        ))
        .expect("a manifest")
    }

    /// What a pull request that adds an entry is checked by.
    #[test]
    fn every_entry_in_the_shipped_list_can_be_used() {
        let problems = parse(LIST).expect("a list").problems;
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn a_bad_entry_does_not_hide_the_others() {
        for (from, to, said) in [
            ("\"example\"", "\"demo\"", "taken"),
            // Parts of Irori itself, and the names of its own secrets.
            ("\"example\"", "\"helpers\"", "taken"),
            ("\"example\"", "\"irori\"", "taken"),
            ("\"example\"", "\"users\"", "taken"),
            ("\"example\"", "\"assistant\"", "taken"),
            ("\"example\"", "\"backup\"", "taken"),
            ("https://example.com/v", "http://example.com/v", "https"),
            ("Example Author", " ", "author"),
            ("version = \"0.2.0\"", "", "version"),
            (&"a".repeat(64), "ABC", "hexadecimal"),
            ("size = 1000", "size = 0", "size"),
            ("size = 1000", "", "size"),
            (
                "[extension.permissions]",
                "[extension.other]",
                "permissions",
            ),
            // Access this Irori has no words for is not left unsaid.
            ("network =", "telepathy = true\nnetwork =", "telepathy"),
            (
                "[extension.permissions]",
                "[extension.without_sign_in]\ntelepathy = true\n[extension.permissions]",
                "telepathy",
            ),
            (
                "[extension.permissions]",
                "[extension.without_sign_in]\npublic_file = \"../key\"\n[extension.permissions]",
                "public_file",
            ),
        ] {
            let bad = example(&[(from, to)]);
            let good = example(&[("id = \"example\"", "id = \"other\"")]);
            let (entries, problems) = list(&[bad, good]);
            let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
            assert_eq!(ids, ["other"], "{to}");
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].contains(said), "{problems:?}");
        }
        // The same id twice: the first stays.
        assert_eq!(list(&[example(&[]), example(&[])]).0.len(), 1);
        // A field from a later Irori is not a problem.
        let newer = example(&[("name =", "signed_by = \"key\"\nname =")]);
        assert_eq!(list(&[newer]).0.len(), 1);
    }

    /// Something else that arrives in its place must not empty the list.
    #[tokio::test]
    async fn only_the_list_is_taken_for_the_list() {
        let text = format!("format = 1\n{}", example(&[]));
        let host = crate::packages::tests::release_host(vec![
            ("/list".into(), text.clone().into_bytes()),
            ("/none".into(), b"format = 1\n".to_vec()),
            ("/empty".into(), Vec::new()),
            ("/page".into(), b"<html>Sign in</html>".to_vec()),
            ("/later".into(), b"format = 2\n".to_vec()),
        ]);
        let (read, bytes) = fetch(&format!("{host}/list")).await.expect("the list");
        assert_eq!((read.entries.len(), bytes), (1, text.into_bytes()));
        let (read, _) = fetch(&format!("{host}/none")).await.expect("a list");
        assert!(read.entries.is_empty(), "every entry was taken off");
        for other in ["empty", "page", "later", "missing"] {
            assert!(fetch(&format!("{host}/{other}")).await.is_err(), "{other}");
        }
    }

    /// An update of Irori can bring a later list than the one kept from before it.
    #[test]
    fn the_kept_list_is_used_unless_this_irori_is_later() {
        let data = tempfile::tempdir().expect("temp dir");
        let path = data.path().join(FILE);
        assert!(kept(&path, "2026-01-01 00:00 UTC").is_none());
        let text = format!("format = 1\n{}", example(&[]));
        crate::extension_index::keep(&path, text.as_bytes()).expect("kept");
        assert_eq!(
            kept(&path, "2026-01-01 00:00 UTC").map(|k| k.entries.len()),
            Some(1)
        );
        assert!(kept(&path, "2999-01-01 00:00 UTC").is_none());
        assert!(kept(&path, crate::build_info::BUILT_AT).is_some());
        std::fs::write(&path, "cut o").expect("written");
        assert!(kept(&path, "2026-01-01 00:00 UTC").is_none());
    }

    #[test]
    fn what_is_installed_is_what_the_current_list_has_and_the_person_was_shown() {
        let before = one(&[]);
        let version = |text: &str| Version::try_from(text).expect("a version");
        let changed = |from: &str, to: &str| Some(one(&[(from, to)]));
        let shown = |text: &str| Shown {
            version: Some(version(text)),
            ..Shown::default()
        };
        let nothing = Shown::default();
        assert!(still_as_shown(&before, Some(before.clone()), &shown("0.2.0")).is_ok());
        assert!(still_as_shown(&before, Some(before.clone()), &nothing).is_ok());
        // The checksum was corrected: the entry of now is the one to go by.
        let corrected = changed(&"a".repeat(64), &"b".repeat(64));
        let now = still_as_shown(&before, corrected, &nothing).expect("the same version");
        assert_eq!(now.packages[TARGET].sha256, "b".repeat(64));
        // The page was read from the current list, and this process had the one before it.
        let newer = || changed("\"0.2.0\"", "\"0.3.0\"");
        assert!(still_as_shown(&before, newer(), &shown("0.3.0")).is_ok());

        let more = || changed("network =", "lan = true\nnetwork =");
        let open = || {
            let table = "[extension.without_sign_in]\nwebhook = true\n[extension.permissions]";
            changed("[extension.permissions]", table)
        };
        for (now, shown, said) in [
            (None, Shown::default(), "taken off the list"),
            (newer(), Shown::default(), "0.3.0 is available now"),
            (newer(), shown("0.2.0"), "0.3.0 is available now"),
            (more(), Shown::default(), "local network"),
            (open(), Shown::default(), "without a sign-in"),
        ] {
            let why = still_as_shown(&before, now, &shown).expect_err(said);
            assert!(why.contains(said), "{why}");
        }
        // The list changed under a page that stayed open: this process has the new entry already,
        // and the person was shown the one before it.
        let page = Shown {
            version: Some(version("0.2.0")),
            permissions: Some(before.permissions.clone()),
            without_sign_in: Some(before.without_sign_in.clone()),
        };
        let current = more().expect("an entry");
        let why = still_as_shown(&current, more(), &page).expect_err("not what was shown");
        assert!(why.contains("local network"), "{why}");
        let current = open().expect("an entry");
        let why = still_as_shown(&current, open(), &page).expect_err("not what was shown");
        assert!(why.contains("without a sign-in"), "{why}");
    }

    /// Neither is under `[permissions]`, and both let in somebody who has not signed in.
    #[test]
    fn what_a_package_opens_without_a_sign_in_has_to_be_in_its_entry() {
        let declares = |lines: &str| {
            let mut manifest = manifest("0.2.0", "");
            let text = format!("iot_class = \"cloud_push\"\nentity_kinds = [\"switch\"]\n{lines}");
            manifest.contributes.protocol = vec![toml::from_str(&text).expect("a protocol")];
            manifest
        };
        let entry = |lines: &str| {
            let table = format!("[extension.without_sign_in]\n{lines}\n[extension.permissions]");
            one(&[("[extension.permissions]", &table)])
        };
        let (webhook, file) = ("webhook = true", "public_file = \"key.pem\"");
        for (lines, said) in [(webhook, "without a sign-in"), (file, "key.pem")] {
            let why = one(&[]).matches(&declares(lines)).expect_err(said);
            assert!(why.contains(said), "{why}");
            assert!(entry(lines).matches(&declares(lines)).is_ok());
        }
        assert!(entry(webhook).matches(&declares(file)).is_err());
        let other = "public_file = \"other.pem\"";
        assert!(entry(other).matches(&declares(file)).is_err());
        assert!(entry(webhook).matches(&declares("")).is_ok());
    }

    /// An entry that this Irori can't use was not taken off.
    #[test]
    fn an_entry_that_cannot_be_used_still_counts_as_listed() {
        let bad = example(&[("size = 1000", "size = 0")]);
        let read = parse(&format!("format = 1\n{bad}")).expect("a list");
        assert!(read.entries.is_empty() && read.ids.contains("example"));
    }

    #[test]
    fn the_package_is_the_one_for_this_version_and_machine() {
        let item = one(&[]);
        assert_eq!(
            item.package_for("aarch64-unknown-linux-musl"),
            "https://example.com/v0.2.0/example-aarch64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(item.unavailable_on(TARGET, "1.0.0"), None);
        assert!(
            item.unavailable_on("riscv64gc-unknown-linux-musl", "1.0.0")
                .is_some_and(|why| why.contains("no package for this machine"))
        );
        assert!(
            item.unavailable_on(TARGET, "0.0.9")
                .is_some_and(|why| why.contains("Requires Irori >=0.1.0"))
        );
    }

    #[test]
    fn a_package_that_asks_for_more_than_was_reviewed_is_refused() {
        let item = one(&[]);
        assert_eq!(
            item.matches(&manifest("0.2.0", "network = [\"api.example.com\"]")),
            Ok(())
        );
        for (version, permissions, said) in [
            ("0.3.0", "", "version is 0.3.0"),
            ("0.2.0", "host_shell = true", "running commands"),
            ("0.2.0", "host_fs = [\"$CONFIG\"]", "saved passwords"),
            ("0.2.0", "host_fs = [\"$DATA\"]", "$DATA"),
            ("0.2.0", "expose = true", "reachable from the internet"),
            ("0.2.0", "lan = true", "local network"),
            ("0.2.0", "bluetooth = true", "Bluetooth"),
            ("0.2.0", "serial = [\"/dev/ttyUSB0\"]", "/dev/ttyUSB0"),
            (
                "0.2.0",
                "api = [\"services:call\"]",
                "control of every device",
            ),
            ("0.2.0", "api = [\"history:read\"]", "history"),
            (
                "0.2.0",
                "network = [\"api.example.com\", \"other.example.com\"]",
                "other.example.com",
            ),
        ] {
            let refused = item
                .matches(&manifest(version, permissions))
                .expect_err(permissions);
            assert!(refused.contains(said), "{refused}");
            assert!(!refused.contains("api.example.com"), "{refused}");
        }
        // Asking for less than was reviewed is fine.
        assert_eq!(item.matches(&manifest("0.2.0", "")), Ok(()));
    }
}
