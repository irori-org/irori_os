//! `cargo xtask check-crates`: `irori-types` and `irori-protocol`, which extensions outside this
//! repository build against, are ready to publish (`crates/CHANGELOG.md`).
//!
//! `cargo xtask check-crate-changes`: neither breaks its published interface without a version
//! that says so.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, bail, ensure};
use irori_types::{CoreRequirement, ExtensionManifest, Version};

const CRATES: [&str; 2] = ["irori-types", "irori-protocol"];

/// The extension that is built from outside the workspace.
const OUTSIDE: &str = "fixtures/outside-extension";

/// The version of `cargo-semver-checks` CI uses, and the Rust version it runs with. Each one reads
/// the documentation format of the Rust versions it knows, so raise both at once, in
/// `.github/workflows/ci.yml` too.
const SEMVER_CHECKS: &str = "0.52.0";
const SEMVER_CHECKS_RUST: &str = "1.98.1";

/// `release` is the Irori release the crates are about to be published from; without it, this is the
/// source of the next one.
pub fn check(release: Option<&str>) -> anyhow::Result<()> {
    let root = workspace_root();
    let version = crates_version(&root)?;
    let works_with = works_with(&read(&root, "crates/CHANGELOG.md")?, &version)?;
    let next = match release {
        Some(release) => release.to_owned(),
        None => read(&root, "crates/irori-types/next-release")?,
    };
    let next = Version::try_from(next.trim().to_owned())?;
    ensure!(
        works_with.matches(&next),
        "crates/CHANGELOG.md says {version} works with Irori {works_with}, which leaves out \
         {next}, the release this source is for"
    );
    // crates.io is asked only when the answer matters.
    if starts_a_row_elsewhere(&version, &works_with, &next)? {
        for name in CRATES {
            ensure!(
                lists_version(&published_versions(name)?, &version)?,
                "crates/CHANGELOG.md says {version} works with Irori {works_with}, but {name} \
                 {version} isn't on crates.io and this source is for {next}: start its row at {next}"
            );
        }
    }
    check_outside_manifests(&root, &version, &works_with)?;
    build_outside(&root, &version)?;
    println!("crates OK ({version}, for Irori {works_with})");
    Ok(())
}

pub fn check_changes() -> anyhow::Result<()> {
    let root = workspace_root();
    let version = crates_version(&root)?;
    // Asked of crates.io itself: nobody has to record what was published.
    let mut published = Vec::new();
    for name in CRATES {
        if !published_versions(name)?.is_empty() {
            published.push(name);
        }
    }
    if published.is_empty() {
        println!("neither crate is on crates.io yet, so there is nothing to compare with");
        return Ok(());
    }
    output(cargo().args(["semver-checks", "--version"])).with_context(|| {
        format!(
            "`cargo-semver-checks` isn't installed; run \
             `cargo install cargo-semver-checks@{SEMVER_CHECKS} --locked`"
        )
    })?;
    // Without a baseline option it compares with the newest version on crates.io.
    let mut command = cargo();
    command.current_dir(&root).arg("semver-checks");
    for name in published {
        command.args(["--package", name]);
    }
    run(&mut command).with_context(|| {
        format!(
            "cargo-semver-checks failed. If it lists a breaking change above, {version} doesn't \
             allow it: raise the version (CONTRIBUTING.md, \"The extension crates' version\"). \
             If it couldn't read the documentation format, run this again with \
             RUSTUP_TOOLCHAIN={SEMVER_CHECKS_RUST}"
        )
    })
}

/// What crates.io's index says about this crate: a line of JSON for each version, or nothing for a
/// crate it doesn't have. Failing to ask is an error, not a no: the checks must not pass because
/// the network was down.
fn published_versions(name: &str) -> anyhow::Result<String> {
    let url = index_url(name);
    let answer = output(Command::new("curl").args([
        "--silent",
        "--show-error",
        "--retry",
        "3",
        "--max-time",
        "30",
        "--write-out",
        "\n%{http_code}",
        &url,
    ]))?;
    let (versions, status) = answer.rsplit_once('\n').unwrap_or_default();
    match status.trim() {
        "200" => Ok(versions.to_owned()),
        "404" => Ok(String::new()),
        other => bail!("crates.io answered {other} for {url}"),
    }
}

/// Whether the index lines of a crate have this version. A withdrawn one counts: its number can't
/// be published again.
fn lists_version(versions: &str, version: &str) -> anyhow::Result<bool> {
    for line in versions.lines().filter(|line| !line.trim().is_empty()) {
        let entry: serde_json::Value =
            serde_json::from_str(line).context("can't read crates.io's index")?;
        if entry["vers"] == version {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where crates.io's index lists the versions of a crate whose name has four letters or more.
fn index_url(name: &str) -> String {
    format!(
        "https://index.crates.io/{}/{}/{name}",
        &name[..2],
        &name[2..4]
    )
}

/// The one version of both crates, checked to be the same in every place that names it.
fn crates_version(root: &Path) -> anyhow::Result<String> {
    let workspace: toml::Table = toml::from_str(&read(root, "Cargo.toml")?)?;
    let mut versions = Vec::new();
    for name in CRATES {
        let file = format!("crates/{name}/Cargo.toml");
        let manifest: toml::Table = toml::from_str(&read(root, &file)?)?;
        let own = manifest["package"].get("version").and_then(|v| v.as_str());
        versions.push((file, own.map(str::to_owned)));
        let dependency = &workspace["workspace"]["dependencies"][name];
        let named = dependency.get("version").and_then(|v| v.as_str());
        versions.push((
            format!("Cargo.toml ([workspace.dependencies] {name})"),
            named.map(str::to_owned),
        ));
    }
    same_version(&versions)
}

fn same_version(versions: &[(String, Option<String>)]) -> anyhow::Result<String> {
    let Some((_, Some(first))) = versions.first() else {
        bail!("{} has no version of its own", CRATES[0]);
    };
    if versions.iter().any(|(_, v)| v.as_ref() != Some(first)) {
        let list: Vec<String> = versions
            .iter()
            .map(|(place, v)| format!("  - {place}: {}", v.as_deref().unwrap_or("none")))
            .collect();
        bail!(
            "irori-types and irori-protocol share one version, but these differ:\n{}",
            list.join("\n")
        );
    }
    Ok(first.clone())
}

/// `0.1.4` is in the `0.1` series: what an extension asks for, and what the changelog has a row
/// for.
fn series(version: &str) -> anyhow::Result<String> {
    let (major, minor, _) = Version::try_from(version.to_owned())?.release();
    Ok(format!("{major}.{minor}"))
}

/// The Irori versions the changelog says `version` works with. The version also needs a section
/// that says what changed.
fn works_with(changelog: &str, version: &str) -> anyhow::Result<CoreRequirement> {
    ensure!(
        changelog
            .lines()
            .filter_map(|line| line.strip_prefix("## "))
            .any(|title| title.split_whitespace().next() == Some(version)),
        "crates/CHANGELOG.md has no `## {version}` section"
    );
    let row = format!("| {}.x |", series(version)?);
    let requirement = changelog
        .lines()
        .find(|line| line.starts_with(&row))
        .and_then(|line| line.split_once("`irori = \""))
        .and_then(|(_, rest)| rest.split_once("\"`"))
        .map(|(requirement, _)| requirement)
        .with_context(|| {
            format!("crates/CHANGELOG.md has no `{row} … | `irori = \">=…\"` |` row")
        })?;
    Ok(CoreRequirement::try_from(requirement.to_owned())?)
}

/// Whether `version` is the first of its row and the row starts at another Irori release than the
/// one this source is for. That is right only once it is published: until then the crates may still
/// gain something an older Irori refuses. A later version in the same row (`0.1.1`) keeps the row's
/// start.
fn starts_a_row_elsewhere(
    version: &str,
    works_with: &CoreRequirement,
    next: &Version,
) -> anyhow::Result<bool> {
    let (_, _, patch) = Version::try_from(version.to_owned())?.release();
    let start = works_with.as_str().split(',').next().unwrap_or_default();
    Ok(patch == 0 && start != format!(">={next}"))
}

/// The outside extension asks for this version of the crates, and its manifest has the line the
/// changelog tells authors to write.
fn check_outside_manifests(
    root: &Path,
    version: &str,
    works_with: &CoreRequirement,
) -> anyhow::Result<()> {
    let extension: ExtensionManifest =
        toml::from_str(&read(root, &format!("{OUTSIDE}/irori-extension.toml"))?)?;
    ensure!(
        extension.extension.irori == *works_with,
        "{OUTSIDE}/irori-extension.toml requires Irori {}, but crates/CHANGELOG.md says {works_with}",
        extension.extension.irori
    );
    // A different series would be fetched from crates.io instead of being replaced below.
    let series = series(version)?;
    let cargo: toml::Table = toml::from_str(&read(root, &format!("{OUTSIDE}/Cargo.toml"))?)?;
    for name in CRATES {
        ensure!(
            cargo["dependencies"].get(name).and_then(|v| v.as_str()) == Some(series.as_str()),
            "{OUTSIDE}/Cargo.toml should depend on `{name} = \"{series}\"`"
        );
    }
    Ok(())
}

/// Packages both crates and builds an extension against the packages, all outside the
/// repository, so nothing can lean on a file that isn't published.
fn build_outside(root: &Path, version: &str) -> anyhow::Result<()> {
    let target = target_directory(root)?;
    let mut package = cargo();
    // CI checks out a clean tree; at the machine this also has to work before committing.
    package
        .current_dir(root)
        .args(["package", "--locked", "--allow-dirty"]);
    for name in CRATES {
        package.args(["--package", name]);
    }
    run(&mut package)?;

    let outside = tempfile::tempdir()?;
    let extension = outside.path().join("extension");
    std::fs::create_dir_all(extension.join("src"))?;
    for file in ["Cargo.toml", "irori-extension.toml", "src/main.rs"] {
        std::fs::copy(root.join(OUTSIDE).join(file), extension.join(file))?;
    }
    // The same versions of everything else as Irori itself, so this build doesn't change when
    // some other crate has a new release. Cargo drops the entries it doesn't need.
    std::fs::copy(root.join("Cargo.lock"), extension.join("Cargo.lock"))?;

    let mut build = cargo();
    build
        .current_dir(&extension)
        .arg("build")
        .env("CARGO_TARGET_DIR", target.join("outside-extension"))
        // An author's own variable of that name must not reach the crate's build script, which
        // refuses a value like this one inside the repository.
        .env("IRORI_VERSION", "not-a-version");
    for name in CRATES {
        let package = target.join(format!("package/{name}-{version}.crate"));
        run(Command::new("tar")
            .arg("-xzf")
            .arg(&package)
            .arg("-C")
            .arg(outside.path()))?;
        let unpacked = outside.path().join(format!("{name}-{version}"));
        let path = toml::Value::from(unpacked.to_string_lossy().into_owned());
        build
            .arg("--config")
            .arg(format!("patch.crates-io.{name}.path={path}"));
    }
    run(&mut build)
}

fn target_directory(root: &Path) -> anyhow::Result<PathBuf> {
    let metadata = output(cargo().current_dir(root).args([
        "metadata",
        "--locked",
        "--no-deps",
        "--format-version",
        "1",
    ]))?;
    let metadata: serde_json::Value = serde_json::from_str(&metadata)?;
    let directory = metadata["target_directory"]
        .as_str()
        .context("`cargo metadata` names no target directory")?;
    Ok(directory.into())
}

fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

fn run(command: &mut Command) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("couldn't run {command:?}"))?;
    ensure!(status.success(), "{command:?} failed ({status})");
    Ok(())
}

fn output(command: &mut Command) -> anyhow::Result<String> {
    let output = command
        .output()
        .with_context(|| format!("couldn't run {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn read(root: &Path, relative: &str) -> anyhow::Result<String> {
    std::fs::read_to_string(root.join(relative)).with_context(|| format!("can't read {relative}"))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask/ has a parent")
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "\
| Crates | Works with Irori | In the manifest |
|---|---|---|
| 0.2.x | 1.12.0 and later | `irori = \">=1.12.0\"` |
| 0.1.x | 1.10.0 to 1.11 | `irori = \">=1.10.0, <1.12.0\"` |

## 0.2.0 (not yet published)

## 0.1.1
";

    #[test]
    fn the_changelog_says_which_irori_a_version_works_with() -> anyhow::Result<()> {
        assert_eq!(works_with(CHANGELOG, "0.2.0")?.as_str(), ">=1.12.0");
        assert_eq!(
            works_with(CHANGELOG, "0.1.1")?.as_str(),
            ">=1.10.0, <1.12.0"
        );
        Ok(())
    }

    #[test]
    fn a_version_needs_both_a_section_and_a_row() {
        // No section: 0.1.10 isn't 0.1.1.
        assert!(works_with(CHANGELOG, "0.1.10").is_err());
        // A section and no row.
        assert!(works_with("## 0.3.0\n", "0.3.0").is_err());
    }

    #[test]
    fn a_new_row_starts_at_the_next_release_until_it_is_published() -> anyhow::Result<()> {
        let elsewhere = |version: &str, next: &str| -> anyhow::Result<bool> {
            let next = Version::try_from(next.to_owned())?;
            starts_a_row_elsewhere(version, &works_with(CHANGELOG, version)?, &next)
        };
        assert!(!elsewhere("0.2.0", "1.12.0")?);
        // Irori moved on.
        assert!(elsewhere("0.2.0", "1.13.0")?);
        // Another version in a row that already exists.
        assert!(!elsewhere("0.1.1", "1.11.0")?);
        Ok(())
    }

    #[test]
    fn a_version_is_published_if_the_index_lists_it() -> anyhow::Result<()> {
        let index = "{\"name\":\"irori-types\",\"vers\":\"0.1.0\",\"yanked\":true}\n\
                     {\"name\":\"irori-types\",\"vers\":\"0.1.10\",\"yanked\":false}\n";
        assert!(lists_version(index, "0.1.0")?);
        assert!(!lists_version(index, "0.1.1")?);
        assert!(!lists_version("", "0.1.0")?);
        assert!(lists_version("not json", "0.1.0").is_err());
        Ok(())
    }

    #[test]
    fn a_version_named_in_one_place_only_is_an_error() {
        let place = |v: Option<&str>| ("somewhere".to_owned(), v.map(str::to_owned));
        let same = [place(Some("0.1.0")), place(Some("0.1.0"))];
        assert_eq!(same_version(&same).ok().as_deref(), Some("0.1.0"));
        assert!(same_version(&[place(Some("0.1.0")), place(Some("0.2.0"))]).is_err());
        assert!(same_version(&[place(Some("0.1.0")), place(None)]).is_err());
        assert!(same_version(&[place(None), place(None)]).is_err());
    }

    #[test]
    fn a_crate_is_looked_up_where_the_index_lists_it() {
        assert_eq!(
            index_url("irori-types"),
            "https://index.crates.io/ir/or/irori-types"
        );
    }
}
