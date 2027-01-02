//! Releasing extensions: reading the tag that releases one, and writing the index of releases.
//!
//! Every release that carries extension packages, Irori's own (`v1.10.0`) or one extension's
//! (`ext-tplink-v0.3.1`), also carries `extensions.json`, which says what is in it:
//!
//! `cargo xtask extension-index describe --tag <tag> --dist <dir>` writes it into `<dir>`, from
//! the packages there and the manifests of this checkout.
//!
//! `cargo xtask extension-index merge --out <file> <extensions.json>...` puts those of all
//! releases, oldest first, into the one index Irori reads (`crates/irori/src/extension_index.rs`).
//! The index is always made again from every release and never added to, so two releases at once
//! can't lose each other's entries, and a deleted release leaves it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use irori_types::{CoreRequirement, ExtensionId, ExtensionManifest, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::package::{self, Official};

/// Raised when an older Irori could no longer read the index.
const FORMAT: u32 = 1;

/// What the release workflows build for. A release that has an extension for only some of these
/// is missing a file.
const TARGETS: [&str; 4] = [
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-musl",
];

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Index {
    format: u32,
    extensions: Vec<Release>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Release {
    id: ExtensionId,
    version: Version,
    irori: CoreRequirement,
    tag: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    full_access: bool,
    /// Whether it makes Irori reachable from the internet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expose: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    network: Vec<String>,
    packages: BTreeMap<String, Package>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Package {
    file: String,
    sha256: String,
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["describe", "--tag", tag, "--dist", dist] => {
            let root = package::workspace_root();
            let dist = Path::new(dist);
            let index = describe(&root, tag, dist)?;
            println!("{} extensions in {tag}", index.extensions.len());
            write(&dist.join("extensions.json"), &index)
        }
        ["merge", "--out", out, files @ ..] => {
            let indexes = files
                .iter()
                .map(|file| {
                    let text = fs::read(file).with_context(|| format!("can't read {file}"))?;
                    serde_json::from_slice(&text)
                        .with_context(|| format!("{file} isn't a release's extensions.json"))
                })
                .collect::<anyhow::Result<Vec<Index>>>()?;
            let index = merge(indexes, &withdrawn(&package::workspace_root())?)?;
            println!("{} extension releases", index.extensions.len());
            write(Path::new(out), &index)
        }
        other => bail!(
            "unexpected arguments to `extension-index`: {other:?}; it takes\n  \
             describe --tag <tag> --dist <dir>\n  merge --out <file> <extensions.json>..."
        ),
    }
}

/// Checks the tag that releases one extension and prints what the workflow needs to know, in the
/// `name=value` lines of a GitHub Actions output.
pub fn tag(tag: &str) -> anyhow::Result<()> {
    let root = package::workspace_root();
    let (id, version) = parse_tag(tag)?;
    let items = package::catalog(&root)?;
    let Some(item) = items.iter().find(|item| item.id == id.as_str()) else {
        bail!("tag `{tag}`: extensions/official.toml has no extension `{id}`");
    };
    let manifest = manifest(&root, item)?;
    for (file, declared) in [
        ("irori-extension.toml", manifest.extension.version.as_str()),
        ("extensions/official.toml", item.version.as_str()),
    ] {
        if declared != version.as_str() {
            bail!("tag `{tag}` releases {version}, but {id} is {declared} in {file}");
        }
    }
    if withdrawn(&root)?.contains(&(id.clone(), version.clone())) {
        bail!("tag `{tag}`: {id} {version} is in extensions/withdrawn.toml; raise its version");
    }
    let source = root.join(&item.source);
    let page = package::page_dir(&source.join("irori-extension.toml"))?;
    println!("id={id}");
    println!("name={}", manifest.extension.name);
    println!("version={version}");
    println!("prerelease={}", version.pre_release().is_some());
    // Whether there is a page to build first. A plain one is packed as it is.
    let built = page.is_some_and(|page| package::needs_build(&source.join(page.as_str())));
    println!("has_page={built}");
    Ok(())
}

/// `ext-tplink-v0.3.1` as `tplink` and `0.3.1`. An id holds no `-`, so the first `-v` ends it.
fn parse_tag(tag: &str) -> anyhow::Result<(ExtensionId, Version)> {
    let shape = || format!("tag `{tag}` isn't ext-<id>-v<version>, like ext-tplink-v0.3.1");
    let (id, version) = tag
        .strip_prefix("ext-")
        .and_then(|rest| rest.split_once("-v"))
        .with_context(shape)?;
    Ok((
        ExtensionId::try_from(id).with_context(shape)?,
        Version::try_from(version).with_context(shape)?,
    ))
}

fn manifest(root: &Path, item: &Official) -> anyhow::Result<ExtensionManifest> {
    let path = root.join(&item.source).join("irori-extension.toml");
    let text =
        fs::read_to_string(&path).with_context(|| format!("can't read {}", path.display()))?;
    irori_protocol::parse_manifest(&text)
        .map_err(|why| anyhow::anyhow!("{}: {why}", path.display()))
}

/// What the release `tag` holds: the extension it's named for, or for Irori's own release every
/// extension in the catalog.
fn describe(root: &Path, tag: &str, dist: &Path) -> anyhow::Result<Index> {
    let mut items = package::catalog(root)?;
    if tag.starts_with("ext-") {
        let (id, _) = parse_tag(tag)?;
        items.retain(|item| item.id == id.as_str());
    }
    if items.is_empty() {
        bail!("`{tag}` releases no extension in extensions/official.toml");
    }
    let extensions = items
        .iter()
        .map(|item| {
            let manifest = manifest(root, item)?;
            let packages = TARGETS
                .iter()
                .map(|target| {
                    let file = format!("{}-{target}.tar.gz", item.bin);
                    let path = dist.join(&file);
                    let bytes = fs::read(&path)
                        .with_context(|| format!("can't read {}", path.display()))?;
                    let sha256 = Sha256::digest(&bytes)
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect();
                    Ok(((*target).to_owned(), Package { file, sha256 }))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(Release {
                full_access: manifest.permissions.full_access(),
                expose: manifest.permissions.expose,
                network: manifest
                    .permissions
                    .network
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                id: manifest.extension.id,
                version: manifest.extension.version,
                irori: manifest.extension.irori,
                tag: tag.to_owned(),
                packages,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(Index {
        format: FORMAT,
        extensions,
    })
}

/// The versions in `extensions/withdrawn.toml`. Deleting a release isn't enough to withdraw a
/// version that a release of Irori carries as well.
fn withdrawn(root: &Path) -> anyhow::Result<BTreeSet<(ExtensionId, Version)>> {
    let text = fs::read_to_string(root.join("extensions/withdrawn.toml"))
        .context("extensions/withdrawn.toml is missing")?;
    parse_withdrawn(&text).context("extensions/withdrawn.toml is invalid")
}

fn parse_withdrawn(text: &str) -> anyhow::Result<BTreeSet<(ExtensionId, Version)>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        #[serde(default)]
        withdrawn: Vec<Entry>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        id: ExtensionId,
        version: Version,
        #[serde(rename = "why")]
        _why: String,
    }
    let file: File = toml::from_str(text)?;
    let entries = file.withdrawn.into_iter();
    Ok(entries.map(|entry| (entry.id, entry.version)).collect())
}

/// Every version once, from the release that had it first: most releases of Irori carry most
/// extensions unchanged, and a version that has been published doesn't become another file.
/// Pre-releases, of an extension or of Irori, are left out: nobody is offered one. So are the
/// withdrawn versions, whichever release carries them.
fn merge(
    indexes: Vec<Index>,
    withdrawn: &BTreeSet<(ExtensionId, Version)>,
) -> anyhow::Result<Index> {
    let mut seen = BTreeSet::new();
    let mut extensions = Vec::new();
    for index in indexes {
        if index.format != FORMAT {
            bail!("can't merge an index of format {}", index.format);
        }
        for release in index.extensions {
            let of_irori = !release.tag.starts_with("ext-");
            if release.version.pre_release().is_some() || (of_irori && release.tag.contains('-')) {
                continue;
            }
            let version = (release.id.clone(), release.version.clone());
            if !withdrawn.contains(&version) && seen.insert(version) {
                extensions.push(release);
            }
        }
    }
    extensions.sort_by(|a, b| (&a.id, &a.version).cmp(&(&b.id, &b.version)));
    Ok(Index {
        format: FORMAT,
        extensions,
    })
}

fn write(path: &Path, index: &Index) -> anyhow::Result<()> {
    let text = serde_json::to_string_pretty(index)? + "\n";
    fs::write(PathBuf::from(path), text).with_context(|| format!("can't write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_names_an_extension_and_its_version() {
        let parsed = |tag| {
            parse_tag(tag)
                .ok()
                .map(|(id, version)| (id.to_string(), version.to_string()))
        };
        assert_eq!(
            parsed("ext-tplink-v0.3.1"),
            Some(("tplink".into(), "0.3.1".into()))
        );
        assert_eq!(
            parsed("ext-met_no-v1.0.0-beta.1"),
            Some(("met_no".into(), "1.0.0-beta.1".into()))
        );
        for wrong in [
            "v1.10.0",
            "ext-tplink",
            "ext-tplink-0.3.1",
            "ext-tplink-v0.3",
            "ext-tplink-vv0.3.1",
            "ext--v0.3.1",
            "ext-TPLink-v0.3.1",
            "ext-tplink-v0.3.1+build",
        ] {
            assert_eq!(parsed(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_tag_has_to_agree_with_the_manifest() {
        let items = package::catalog(&package::workspace_root()).expect("the catalog");
        for item in &items {
            tag(&format!("ext-{}-v{}", item.id, item.version)).expect("what is declared");
        }
        let wrong = tag("ext-tplink-v999.0.0").expect_err("not its version");
        assert!(wrong.to_string().contains("releases 999.0.0"), "{wrong}");
        assert!(tag("ext-no_such_extension-v1.0.0").is_err());
    }

    #[test]
    fn a_release_describes_the_packages_in_it_and_misses_none() {
        let root = package::workspace_root();
        let dist = tempfile::tempdir().expect("a directory");
        let items = package::catalog(&root).expect("the catalog");
        for item in &items {
            for target in TARGETS {
                let file = dist.path().join(format!("{}-{target}.tar.gz", item.bin));
                fs::write(file, "abc").expect("written");
            }
        }
        let all = describe(&root, "v1.10.0", dist.path()).expect("described");
        assert_eq!(all.extensions.len(), items.len());

        let one = describe(&root, "ext-tplink-v0.3.1", dist.path()).expect("described");
        let [tplink] = one.extensions.as_slice() else {
            panic!("only its own extension: {one:?}");
        };
        assert_eq!(tplink.id.as_str(), "tplink");
        assert_eq!(tplink.packages.len(), TARGETS.len());
        assert_eq!(
            tplink.packages["aarch64-apple-darwin"].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        fs::remove_file(
            dist.path()
                .join("irori-ext-tplink-x86_64-apple-darwin.tar.gz"),
        )
        .expect("removed");
        assert!(describe(&root, "ext-tplink-v0.3.1", dist.path()).is_err());
    }

    fn release(tag: &str, version: &str, irori: &str) -> Release {
        let packages = TARGETS.map(|target| {
            let package = Package {
                file: format!("irori-ext-tplink-{target}.tar.gz"),
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            };
            (target.to_owned(), package)
        });
        Release {
            id: ExtensionId::try_from("tplink").expect("an id"),
            version: Version::try_from(version).expect("a version"),
            irori: CoreRequirement::try_from(irori).expect("a requirement"),
            tag: tag.to_owned(),
            full_access: false,
            expose: false,
            network: Vec::new(),
            packages: packages.into(),
        }
    }

    #[test]
    fn a_withdrawn_version_is_left_out_whichever_release_has_it() {
        let withdrawn = parse_withdrawn(
            "[[withdrawn]]\nid = \"tplink\"\nversion = \"0.3.1\"\nwhy = \"It fails.\"",
        )
        .expect("read");
        let releases = vec![
            release("v1.10.0", "0.3.0", ">=1.4.0"),
            release("ext-tplink-v0.3.1", "0.3.1", ">=1.4.0"),
            release("v1.11.0", "0.3.1", ">=1.4.0"),
        ];
        let index = Index {
            format: FORMAT,
            extensions: releases,
        };
        let merged = merge(vec![index], &withdrawn).expect("merged");
        let left: Vec<&str> = merged
            .extensions
            .iter()
            .map(|r| r.version.as_str())
            .collect();
        assert_eq!(left, ["0.3.0"]);
        super::withdrawn(&package::workspace_root()).expect("the repository's own list");
    }

    /// The merged index is the fixture `crates/irori` reads in its own tests, so a change to what
    /// is written that Irori couldn't read fails one side or the other.
    #[test]
    fn releases_merge_into_the_index_irori_reads() {
        let mut reaches_more = release("ext-tplink-v0.10.0", "0.10.0", ">=2.0.0");
        reaches_more.full_access = true;
        reaches_more.expose = true;
        reaches_more.network = vec!["example.com".into()];
        let oldest_first = [
            release("v1.10.0", "0.3.0", ">=1.4.0"),
            release("ext-tplink-v0.3.1", "0.3.1", ">=1.4.0"),
            release("ext-tplink-v0.4.0-beta.1", "0.4.0-beta.1", ">=1.4.0"),
            release("v1.11.0-rc.1", "0.4.0", ">=1.10.0"),
            release("v1.11.0", "0.4.0", ">=1.10.0"),
            release("v1.12.0", "0.4.0", ">=1.10.0"),
            reaches_more,
        ];
        let merged = merge(
            oldest_first
                .into_iter()
                .map(|release| Index {
                    format: FORMAT,
                    extensions: vec![release],
                })
                .collect(),
            &BTreeSet::new(),
        )
        .expect("merged");

        let dir = tempfile::tempdir().expect("a directory");
        let written = dir.path().join("index.json");
        write(&written, &merged).expect("written");
        let fixture = package::workspace_root().join("fixtures/extension-index/index.json");
        assert_eq!(
            fs::read_to_string(&written).expect("written"),
            fs::read_to_string(&fixture).expect("fixtures/extension-index/index.json"),
        );
    }
}
