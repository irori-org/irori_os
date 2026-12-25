//! The reviewed list of extensions from other authors (`extensions/community.toml`), and
//! installing from it (`docs/specs/extensions.md` §3.1).
//!
//! It is separate from the official catalog on purpose. Being listed gives an extension nothing
//! but a place on the Extensions page: it is not marked official, not trusted with regular users,
//! not updated by an automation and not reinstalled by a restore.
//!
//! An entry names one version, what that version may access, and the SHA-256 of each package.
//! What was reviewed is therefore what is installed: a package that has changed since, or whose
//! manifest asks for more than its entry says, is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use irori_types::{
    CoreRequirement, Description, ExtensionId, ExtensionManifest, Name, NetworkHost, Version,
};
use serde::Deserialize;

const LIST: &str = include_str!("../../../extensions/community.toml");

/// Reads the list from this file instead, to try an entry before proposing it.
const LIST_FILE: &str = "IRORI_COMMUNITY_LIST";

/// The build target packages are chosen by.
pub const TARGET: &str = env!("IRORI_TARGET");

const AUTHOR_MAX: usize = 100;
const LICENSE_MAX: usize = 100;

/// One extension from another author. A field this Irori does not know is ignored, so a newer
/// list can still be read.
#[derive(Debug, Clone, Deserialize)]
pub struct Listed {
    pub id: ExtensionId,
    pub name: Name,
    pub author: String,
    pub license: String,
    /// The address of its repository.
    pub source: String,
    /// The page that lists its releases.
    pub releases: String,
    pub category: String,
    pub description: Description,
    /// The version that was reviewed, and the only one Install fetches.
    pub version: Version,
    pub irori: CoreRequirement,
    /// What it may access, as its manifest says. A package that asks for more is refused.
    pub full_access: bool,
    pub expose: bool,
    #[serde(default)]
    pub network: Vec<NetworkHost>,
    /// The package's address, with `{version}` and `{target}` filled in at install.
    package: String,
    /// The package's SHA-256 for each target it is built for.
    sha256: BTreeMap<String, String>,
}

impl Listed {
    fn check(&self) -> Result<(), String> {
        for (field, value, max) in [
            ("author", &self.author, AUTHOR_MAX),
            ("license", &self.license, LICENSE_MAX),
        ] {
            if value.trim().is_empty()
                || value.chars().count() > max
                || value.chars().any(char::is_control)
            {
                return Err(format!(
                    "`{field}` must be one line of 1 to {max} characters"
                ));
            }
        }
        for (field, address) in [
            ("source", &self.source),
            ("releases", &self.releases),
            ("package", &self.package),
        ] {
            if !address.starts_with("https://")
                || address.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(format!("`{field}` must be an https:// address"));
            }
        }
        if self.sha256.is_empty() {
            return Err("`sha256` names no package".into());
        }
        if self.sha256.len() > 1 && !self.package.contains("{target}") {
            return Err("`package` needs `{target}`: it is built for more than one".into());
        }
        for (target, sum) in &self.sha256 {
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
        (!self.sha256.contains_key(target))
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
        let permissions = &manifest.permissions;
        let reviewed: BTreeSet<&NetworkHost> = self.network.iter().collect();
        let differs = if manifest.extension.version != self.version {
            Some(format!("its version is {}", manifest.extension.version))
        } else if permissions.full_access() && !self.full_access {
            Some("it asks for full access to this machine".into())
        } else if permissions.expose && !self.expose {
            Some("it makes Irori reachable from the internet".into())
        } else {
            permissions
                .network
                .iter()
                .find(|host| !reviewed.contains(host))
                .map(|host| format!("it connects to {host}"))
        };
        match differs {
            Some(how) => Err(format!(
                "the package of `{}` is not the one that was reviewed: {how}. It was not installed.",
                self.id
            )),
            None => Ok(()),
        }
    }
}

/// Every listed extension, in the file's order.
pub fn listed() -> Vec<Listed> {
    read().0
}

fn read() -> (Vec<Listed>, Vec<String>) {
    match std::env::var_os(LIST_FILE) {
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(text) => parse(&text),
            Err(e) => (Vec::new(), vec![e.to_string()]),
        },
        None => parse(LIST),
    }
}

/// Logs what is wrong with the list, once at start: whoever tries an entry has to be told why it
/// is not shown.
pub fn report() {
    for problem in read().1 {
        tracing::warn!("the list of extensions from other authors: {problem}");
    }
}

pub fn listed_by_id(id: &ExtensionId) -> Option<Listed> {
    listed().into_iter().find(|item| &item.id == id)
}

/// The entries of a list that can be used, and what is wrong with the others. One bad entry does
/// not hide the rest.
fn parse(text: &str) -> (Vec<Listed>, Vec<String>) {
    let mut file: toml::Table = match toml::from_str(text) {
        Ok(file) => file,
        Err(e) => return (Vec::new(), vec![e.to_string()]),
    };
    let items = match file.remove("extension") {
        Some(toml::Value::Array(items)) => items,
        Some(_) => return (Vec::new(), vec!["`extension` is not a list".into()]),
        None => return (Vec::new(), Vec::new()),
    };
    let mut taken: BTreeSet<ExtensionId> = crate::packages::official()
        .into_iter()
        .map(|item| item.id)
        .collect();
    let mut entries = Vec::new();
    let mut problems = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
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
    (entries, problems)
}

/// Downloads a listed extension's package into `dest`, checking it before unpacking anything.
pub fn install(item: &Listed, dest: &Path) -> Result<(), String> {
    let expected = item
        .sha256
        .get(TARGET)
        .ok_or_else(|| format!("there is no package for this machine ({TARGET})"))?;
    let url = item.package_for(TARGET);
    crate::packages::install_url_checked(&url, dest, |archive| verify(archive, expected))
        .map_err(|e| format!("could not install {url}: {e}"))
}

fn verify(archive: &Path, expected: &str) -> Result<(), String> {
    use sha2::{Digest as _, Sha256};
    let bytes = std::fs::read(archive).map_err(|e| e.to_string())?;
    let found: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if found == expected {
        Ok(())
    } else {
        Err("the package is not the one that was reviewed: its SHA-256 differs".into())
    }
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
            full_access = false
            expose = false
            network = ["api.example.com"]
            package = "https://example.com/v{{version}}/example-{{target}}.tar.gz"
            [extension.sha256]
            {TARGET} = "{}"
            "#,
            "a".repeat(64)
        );
        for (from, to) in changes {
            assert!(text.contains(from), "{from}");
            text = text.replace(from, to);
        }
        text
    }

    pub(crate) fn one(changes: &[(&str, &str)]) -> Listed {
        let (mut entries, problems) = parse(&example(changes));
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
        let (_, problems) = parse(LIST);
        assert!(problems.is_empty(), "{problems:#?}");
    }

    /// The list opens when Irori enforces the network, file and device access an extension
    /// declares (ROADMAP C26). The change that finishes that removes this test.
    #[test]
    fn the_shipped_list_is_empty_until_access_is_enforced() {
        assert!(
            parse(LIST).0.is_empty(),
            "extensions/community.toml does not accept entries yet: see CONTRIBUTING.md"
        );
    }

    #[test]
    fn a_bad_entry_does_not_hide_the_others() {
        for (from, to, said) in [
            ("\"example\"", "\"demo\"", "taken"),
            ("https://example.com/v", "http://example.com/v", "https"),
            ("Example Author", " ", "author"),
            ("version = \"0.2.0\"", "", "version"),
            (&"a".repeat(64), "ABC", "hexadecimal"),
        ] {
            let bad = example(&[(from, to)]);
            let good = example(&[("id = \"example\"", "id = \"other\"")]);
            let (entries, problems) = parse(&format!("{bad}\n{good}"));
            let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
            assert_eq!(ids, ["other"], "{to}");
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].contains(said), "{problems:?}");
        }
        // The same id twice: the first stays.
        let twice = format!("{}\n{}", example(&[]), example(&[]));
        assert_eq!(parse(&twice).0.len(), 1);
        // A field from a later Irori is not a problem.
        let newer = example(&[("expose = false", "expose = false\nsigned_by = \"key\"")]);
        assert_eq!(parse(&newer).0.len(), 1);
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
            ("0.2.0", "host_shell = true", "full access"),
            ("0.2.0", "expose = true", "reachable from the internet"),
            (
                "0.2.0",
                "network = [\"other.example.com\"]",
                "other.example.com",
            ),
        ] {
            let refused = item
                .matches(&manifest(version, permissions))
                .expect_err(permissions);
            assert!(refused.contains(said), "{refused}");
        }
    }

    #[test]
    fn a_package_that_changed_since_the_review_is_refused() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let archive = dir.path().join("package.tar.gz");
        std::fs::write(&archive, b"abc").expect("written");
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(verify(&archive, abc), Ok(()));
        std::fs::write(&archive, b"abd").expect("written");
        assert!(verify(&archive, abc).is_err());
    }
}
