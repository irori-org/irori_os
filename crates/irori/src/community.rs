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

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use irori_types::{
    Author, CoreRequirement, Description, ExtensionId, ExtensionManifest, LicenseExpression, Name,
    Permissions, SourceUrl, Version,
};
use serde::Deserialize;

const LIST: &str = include_str!("../../../extensions/community.toml");

/// Reads the list from this file instead, to try an entry before proposing it.
const LIST_FILE: &str = "IRORI_COMMUNITY_LIST";

/// The build target packages are chosen by.
pub const TARGET: &str = env!("IRORI_TARGET");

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
        let differs = if version != &self.version {
            Some(format!("its version is {version}"))
        } else {
            (!more.is_empty()).then(|| format!("it also asks for {}", more.join("; ")))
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
            ("size = 1000", "size = 0", "size"),
            ("size = 1000", "", "size"),
            (
                "[extension.permissions]",
                "[extension.other]",
                "permissions",
            ),
            // Access this Irori has no words for is not left unsaid.
            ("network =", "telepathy = true\nnetwork =", "telepathy"),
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
        let newer = example(&[("name =", "signed_by = \"key\"\nname =")]);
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
