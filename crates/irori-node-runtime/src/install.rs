//! Downloads a managed Node.js runtime and installs one npm package, entirely within the
//! extension's own package directory (`./runtime`, and the package's own folder, relative to the
//! process's working directory — the directory the core installs and runs every extension from).
//! Never touches any Node.js the host might already have.
//!
//! Shells out to `curl` and `tar` rather than adding an HTTP-client and archive-extraction
//! dependency for two downloads: `host_shell = true` is already the honest permission an
//! extension using this declares (it goes on to run `node`/`pnpm` and the package itself), so
//! this doesn't add a new kind of access, just one more thing run under it.
//!
//! **Known limit**: only Linux and macOS, x86_64 or arm64, with glibc. A musl-only host (Alpine,
//! say) can't run the official Node.js build this downloads — there's no second runtime to fall
//! back to, and detecting musl-vs-glibc reliably enough to matter is its own project.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::process::Command;

const RUNTIME_DIR: &str = "runtime";

/// Where a download unpacks before it becomes [`RUNTIME_DIR`]. The extension can be stopped
/// halfway through unpacking (a settings change restarts it, so can a power cut), and `tar`
/// writes `bin/node` long before the rest: unpacked in place, that half a runtime would pass for
/// a whole one on the next start and fail every install after it.
const UNPACKING_DIR: &str = "runtime.partial";

/// A current Node.js LTS. Only used the very first time an extension runs on a machine — after
/// that, whichever version already made it to disk keeps being used, so Irori never silently
/// upgrades the Node underneath a working installation. Both Zigbee2MQTT and the Matter server
/// (22.13 or later, 24 recommended) run on it.
pub const DEFAULT_NODE_VERSION: &str = "24.21.0";

fn platform_target() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("linux-x64"),
        ("linux", "aarch64") => Ok("linux-arm64"),
        ("macos", "x86_64") => Ok("darwin-x64"),
        ("macos", "aarch64") => Ok("darwin-arm64"),
        (os, arch) => Err(format!(
            "no managed Node.js build for {os}/{arch}; this extension supports Linux and macOS, \
             x86_64 or arm64, with glibc"
        )),
    }
}

/// Absolute, always. [`Package::ensure`] runs its command with `current_dir` set to the
/// package's own folder, and both the program to exec and every entry of a `PATH` given to the
/// child resolve against the child's own directory — so a relative `runtime/bin` there means
/// `z2m/runtime/bin`, which is nothing. That failure surfaces as a bare `No such file or
/// directory`, which reads as a Node that was never installed rather than as a path pointing at
/// the wrong place.
fn node_bin_dir() -> PathBuf {
    let relative = Path::new(RUNTIME_DIR).join("bin");
    std::path::absolute(&relative).unwrap_or(relative)
}

/// The managed `node`, once [`ensure_node`] has put it there.
pub fn node_binary() -> PathBuf {
    node_bin_dir().join("node")
}

fn corepack_binary() -> PathBuf {
    node_bin_dir().join("corepack")
}

async fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command
        .output()
        .await
        .map_err(|e| format!("could not run {what}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{what} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Whether `dir` holds a whole runtime: `node`, and the `corepack` that installs packages with
/// it. `corepack` is a link into `lib/`, so this also checks that `lib/` arrived.
fn is_whole_runtime(dir: &Path) -> bool {
    let bin = dir.join("bin");
    bin.join("node").is_file() && bin.join("corepack").is_file()
}

/// Downloads and extracts Node.js if it isn't already provisioned — a one-time cost after the
/// first successful run. It unpacks beside [`RUNTIME_DIR`] and moves in only once whole, so an
/// interrupted unpack starts over rather than leaving a runtime that can't install anything.
pub async fn ensure_node() -> Result<(), String> {
    if is_whole_runtime(Path::new(RUNTIME_DIR)) {
        return Ok(());
    }
    let platform = platform_target()?;
    let version = DEFAULT_NODE_VERSION;
    let archive = format!("node-v{version}-{platform}.tar.gz");
    let url = format!("https://nodejs.org/dist/v{version}/{archive}");
    tracing::info!(%url, "downloading Node.js (only needed once)");

    let unpacking = Path::new(UNPACKING_DIR);
    // Whatever an earlier, interrupted attempt left.
    let _ = tokio::fs::remove_dir_all(unpacking).await;
    tokio::fs::create_dir_all(unpacking)
        .await
        .map_err(|e| format!("could not create {UNPACKING_DIR}: {e}"))?;
    let archive_path = unpacking.join(&archive);
    run(
        Command::new("curl")
            .args([
                "--fail",
                "--location",
                // Redirects may only stay on https. `--location` otherwise lets an https URL
                // redirect to plain http, and since the checksum file is fetched the same way,
                // a downgrade would have the archive checked against an attacker's own hash.
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--silent",
                "--show-error",
                "--output",
            ])
            .arg(&archive_path)
            .arg(&url),
        "curl (downloading Node.js)",
    )
    .await?;

    if let Err(why) = verify_checksum(&archive_path, version, &archive).await {
        let _ = tokio::fs::remove_file(&archive_path).await;
        return Err(why);
    }

    // The archive's own top-level directory is `node-v{version}-{platform}`; strip it so the
    // result lands directly at `runtime/bin/…` regardless of the version downloaded.
    run(
        Command::new("tar")
            .args(["xzf"])
            .arg(&archive_path)
            .args(["--strip-components=1", "-C"])
            .arg(unpacking),
        "tar (extracting Node.js)",
    )
    .await?;
    let _ = tokio::fs::remove_file(&archive_path).await;

    if !is_whole_runtime(unpacking) {
        return Err(format!(
            "extracted {archive} but it has no bin/node and bin/corepack"
        ));
    }
    // A half runtime an older Irori unpacked in place, before this moved in whole.
    if Path::new(RUNTIME_DIR).exists() {
        tokio::fs::remove_dir_all(RUNTIME_DIR)
            .await
            .map_err(|e| format!("could not remove the incomplete {RUNTIME_DIR}: {e}"))?;
    }
    tokio::fs::rename(unpacking, RUNTIME_DIR)
        .await
        .map_err(|e| format!("could not move Node.js into {RUNTIME_DIR}: {e}"))?;
    tracing::info!(version, "Node.js ready");
    Ok(())
}

/// Checks a downloaded archive against the SHA-256 nodejs.org itself publishes for that release,
/// so a corrupted download or a compromised mirror gets caught before anything from the archive
/// ever runs. `SHASUMS256.txt` lists every artifact for the release, one `<hash>  <filename>`
/// line each.
async fn verify_checksum(
    archive_path: &Path,
    version: &str,
    archive_name: &str,
) -> Result<(), String> {
    let url = format!("https://nodejs.org/dist/v{version}/SHASUMS256.txt");
    let output = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        // https only, both hops — see the note on the archive download above.
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .arg(&url)
        .output()
        .await
        .map_err(|e| format!("could not run curl (fetching Node.js checksums): {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "curl (fetching Node.js checksums) failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let sums = String::from_utf8_lossy(&output.stdout);
    let expected = find_checksum(&sums, archive_name)
        .ok_or_else(|| format!("{archive_name} is not listed in SHASUMS256.txt"))?;

    let bytes = tokio::fs::read(archive_path)
        .await
        .map_err(|e| format!("could not read {}: {e}", archive_path.display()))?;
    let actual = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    if actual != expected {
        return Err(format!(
            "{archive_name} failed checksum verification: expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

/// Parses `SHASUMS256.txt`'s `<hash>  <filename>` lines, picking out the one for `archive_name`.
fn find_checksum(sums: &str, archive_name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        (name == archive_name).then(|| hash.to_owned())
    })
}

/// Every npm package of one version of a [`Package`], down to the last dependency, each with its
/// checksum. It's a pnpm project: the three files of the extension's `npm/` folder, compiled in.
/// So every home that installs this version runs the same code, whatever has been published since.
///
/// To change the version, edit it in `npm/package.json` and run `corepack pnpm install
/// --lockfile-only` in that folder. [`Package::check_lock`] is for the extension's tests: it
/// notices a lockfile that was forgotten.
#[derive(Debug, Clone, Copy)]
pub struct Lock {
    /// The version it holds: the one that is installed when settings ask for no other.
    pub version: &'static str,
    /// `package.json`: the package at exactly that version, and in `packageManager` the pnpm that
    /// installs it, with its checksum.
    pub manifest: &'static str,
    /// `pnpm-workspace.yaml`: which native build scripts run, and which don't.
    pub workspace: &'static str,
    /// `pnpm-lock.yaml`.
    pub lockfile: &'static str,
}

/// The one npm package an extension runs, and how to install it.
#[derive(Debug, Clone, Copy)]
pub struct Package {
    /// Its name on npm, e.g. `zigbee2mqtt`.
    pub name: &'static str,
    /// What people call it, for messages: "Zigbee2MQTT".
    pub title: &'static str,
    /// The folder it's installed into, beside `runtime/`, e.g. `z2m`.
    pub dir: &'static str,
    /// The `name` in that folder's own `package.json`.
    pub project: &'static str,
    /// The file that runs it, inside the installed package, e.g. `index.js`.
    pub entry: &'static str,
    /// Dependencies whose native build scripts pnpm may run. pnpm blocks them by default.
    pub allow_builds: &'static [&'static str],
    /// Dependencies whose build scripts are deliberately never run: optional native parts the
    /// extension doesn't use (the Matter server's Bluetooth). Recent pnpm refuses to install
    /// while any build is left undecided, so these are written down as declined.
    pub decline_builds: &'static [&'static str],
    /// The version installed by default, with everything below it.
    pub lock: Lock,
}

impl Package {
    /// Where the installed package itself lives.
    pub fn package_dir(&self) -> PathBuf {
        Path::new(self.dir).join("node_modules").join(self.name)
    }

    /// The file to hand to `node`, once [`Package::ensure`] has installed it.
    pub fn entry(&self) -> PathBuf {
        self.package_dir().join(self.entry)
    }

    /// The installed package's own `"version"`, if it's there at all — used to tell whether the
    /// copy on disk matches what settings now ask for.
    pub fn installed_version(&self) -> Option<String> {
        version_from_package_json(&self.package_dir())
    }

    /// Installs the package via `corepack pnpm` (Node's own bundled package-manager launcher) if
    /// it isn't already there, or if a `version` is given that doesn't match what's already
    /// installed — a settings change pinning (or re-pinning) a version is a deliberate re-install,
    /// not left silently unapplied. `None` installs the version of [`Package::lock`] if nothing is
    /// there yet, and leaves whatever's already installed alone from then on.
    ///
    /// The locked version is installed from its lockfile. For any other version there is none, so
    /// npm decides on that day which versions of the dependencies it gets.
    pub async fn ensure(&self, version: Option<&str>) -> Result<(), String> {
        self.ensure_in(Path::new(""), &corepack_binary(), version)
            .await
    }

    /// [`Package::ensure`] below `base`, with this `corepack`.
    async fn ensure_in(
        &self,
        base: &Path,
        corepack: &Path,
        version: Option<&str>,
    ) -> Result<(), String> {
        let entry = base.join(self.entry());
        if entry.is_file() {
            let installed = version_from_package_json(&base.join(self.package_dir()));
            match version {
                None => return Ok(()),
                Some(wanted) if installed.as_deref() == Some(wanted) => return Ok(()),
                Some(wanted) => {
                    tracing::info!(
                        wanted,
                        package = self.name,
                        "requested version differs, reinstalling"
                    );
                }
            }
        }
        let version = checked_version(version.unwrap_or(self.lock.version), self.title)?;
        let dir = base.join(self.dir);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("could not create {}: {e}", self.dir))?;
        let mut command = Command::new(corepack);
        if version == self.lock.version {
            tracing::info!(version, "installing {} from its lockfile", self.title);
            for (name, contents) in self.lock.files() {
                write(&dir.join(name), contents).await?;
            }
            command.args(["pnpm", "install", "--frozen-lockfile"]);
            // Without a terminal pnpm refuses to replace what another version left in
            // `node_modules`, unless it's told that nobody is there to ask.
            command.env("CI", "true");
        } else {
            tracing::info!(version, "installing {} without a lockfile", self.title);
            claim_as_own_project(&dir, self).await?;
            command.args(["pnpm", "add", "--save-exact"]);
            command.arg(format!("{}@{version}", self.name));
            for allowed in self.allow_builds {
                command.arg(format!("--allow-build={allowed}"));
            }
        }
        run(
            command
                .current_dir(&dir)
                .env("COREPACK_ENABLE_DOWNLOAD_PROMPT", "0")
                .env("PATH", path_with_managed_node()),
            &format!("pnpm (installing {})", self.title),
        )
        .await?;
        if !entry.is_file() {
            return Err(format!(
                "installed {}@{version} but {} still does not exist",
                self.name,
                self.entry().display()
            ));
        }
        Ok(())
    }

    /// Whether [`Package::lock`] belongs to this package and its version, for the extension's
    /// tests: what is wrong, if anything.
    pub fn check_lock(&self) -> Result<(), String> {
        let Lock {
            version,
            manifest,
            workspace,
            lockfile,
        } = self.lock;
        let manifest: serde_json::Value =
            serde_json::from_str(manifest).map_err(|e| format!("package.json: {e}"))?;
        if manifest["name"] != self.project {
            return Err(format!("package.json is not named {}", self.project));
        }
        if manifest["dependencies"] != serde_json::json!({ self.name: version }) {
            return Err(format!(
                "package.json does not ask for exactly {}@{version}, and nothing else",
                self.name
            ));
        }
        let pnpm = manifest["packageManager"].as_str().unwrap_or_default();
        if !(pnpm.starts_with("pnpm@") && pnpm.contains("+sha512.")) {
            return Err("package.json does not name a pnpm with its checksum".into());
        }
        let decided = decisions(self.allow_builds, self.decline_builds);
        if !workspace.contains(&decided) {
            return Err(format!("pnpm-workspace.yaml does not contain:\n{decided}"));
        }
        // What the project asks for comes first in a lockfile, as `specifier` and `version`.
        let specifier = lockfile.lines().find_map(|line| {
            let value = line.trim().strip_prefix("specifier: ")?;
            Some(value.trim_matches('\''))
        });
        if specifier != Some(version) {
            return Err(format!(
                "pnpm-lock.yaml is for {}, not {version}. Run `corepack pnpm install \
                 --lockfile-only` in the npm folder",
                specifier.unwrap_or("nothing")
            ));
        }
        // Each package has one `resolution`, with the checksum of its archive. One that came from
        // elsewhere than the npm registry, such as a git repository, has none.
        let mut packages = 0;
        for line in lockfile.lines().map(str::trim) {
            if let Some(resolution) = line.strip_prefix("resolution: ") {
                packages += 1;
                if !resolution.starts_with("{integrity: sha512-") || resolution.contains("tarball")
                {
                    return Err(format!(
                        "pnpm-lock.yaml has a package without a checksum, or not from the npm registry: {resolution}"
                    ));
                }
            }
        }
        if packages == 0 {
            return Err("pnpm-lock.yaml names no packages".into());
        }
        Ok(())
    }
}

impl Lock {
    fn files(&self) -> [(&'static str, &'static str); 3] {
        [
            ("package.json", self.manifest),
            ("pnpm-workspace.yaml", self.workspace),
            ("pnpm-lock.yaml", self.lockfile),
        ]
    }

    /// The pnpm that installs it, with its checksum: `pnpm@11.0.0+sha512.…`.
    fn package_manager(&self) -> Option<String> {
        let manifest: serde_json::Value = serde_json::from_str(self.manifest).ok()?;
        manifest["packageManager"].as_str().map(str::to_owned)
    }
}

async fn write(path: &Path, contents: &str) -> Result<(), String> {
    tokio::fs::write(path, contents)
        .await
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// `allowBuilds` as `pnpm-workspace.yaml` has it: every dependency with a build script, and
/// whether it runs.
fn decisions(allow: &[&str], decline: &[&str]) -> String {
    let mut all: Vec<(&str, bool)> = allow
        .iter()
        .map(|name| (*name, true))
        .chain(decline.iter().map(|name| (*name, false)))
        .collect();
    if all.is_empty() {
        return String::new();
    }
    all.sort_unstable();
    let mut text = String::from("allowBuilds:\n");
    for (name, runs) in all {
        // Quoted, as JSON is YAML: a scoped name starts with `@`, which YAML reserves.
        text.push_str(&format!("  {}: {runs}\n", serde_json::Value::from(name)));
    }
    text
}

fn version_from_package_json(package_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(package_dir.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Makes `dir` a pnpm project and workspace root of its own, so `pnpm add` installs *there*.
///
/// pnpm doesn't install into the directory it's run from — it installs into the nearest project
/// above it. In a directory with no `package.json` it walks up until it finds one, and whatever
/// it finds (a stray `~/package.json`, the checkout this data directory happens to sit inside)
/// gets the package added to it instead, with pnpm exiting 0 and the folder left empty. A
/// `package.json` alone isn't enough either: a `pnpm-workspace.yaml` anywhere above still takes
/// the lockfile and the `--allow-build` approvals. Both files, right here, stop the walk.
///
/// The workspace file starts with the decided builds ([`decisions`]), so pnpm knows they were
/// decided rather than forgotten. Neither file is overwritten: after the first install they're
/// pnpm's to keep (the dependency in one, the build approvals in the other).
async fn claim_as_own_project(dir: &Path, package: &Package) -> Result<(), String> {
    let mut manifest = serde_json::json!({ "name": package.project, "private": true });
    // The same pnpm as for the locked version. Otherwise corepack takes the newest one.
    if let Some(pnpm) = package.lock.package_manager() {
        manifest["packageManager"] = pnpm.into();
    }
    let manifest = manifest.to_string() + "\n";
    let workspace = decisions(package.allow_builds, package.decline_builds);
    for (name, contents) in [
        ("package.json", manifest.as_str()),
        ("pnpm-workspace.yaml", workspace.as_str()),
    ] {
        let path = dir.join(name);
        if !path.exists() {
            write(&path, contents).await?;
        }
    }
    Ok(())
}

/// Corepack needs `node` reachable on `PATH` to run pnpm with (it shells out to the same
/// interpreter it's running under, resolved by name) — the managed copy isn't on the host's own
/// `PATH`, so it's prepended here rather than relying on one being installed at all.
fn path_with_managed_node() -> std::ffi::OsString {
    let mut path = node_bin_dir().into_os_string();
    if let Ok(existing) = std::env::var("PATH") {
        path.push(":");
        path.push(existing);
    }
    path
}

/// A pinned package version, checked before it goes anywhere near a package spec.
///
/// This value comes from a settings file a person writes, and lands in `pnpm add <name>@…` run
/// with the extension's `host_shell` trust. npm's own spec syntax accepts far more than a version
/// there — an alias, a tarball URL, a git repository — so an unchecked value is a way to have
/// pnpm install and run something else entirely. Only a release version, the thing the setting
/// claims to be: digits and dots, optionally a `-suffix` for a pre-release. `title` names the
/// package in the refusal.
pub fn checked_version<'a>(version: &'a str, title: &str) -> Result<&'a str, String> {
    let (number, pre) = match version.split_once('-') {
        Some((number, pre)) => (number, Some(pre)),
        None => (version, None),
    };
    let number_ok = !number.is_empty()
        && number
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let pre_ok = pre.is_none_or(|pre| {
        !pre.is_empty()
            && pre
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    });
    if number_ok && pre_ok {
        Ok(version)
    } else {
        Err(format!(
            "`{version}` is not a {title} version: digits and dots, e.g. `2.6.2`, \
             optionally with a `-rc.1` style suffix"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a restart in the middle of unpacking used to leave: `node` there, `corepack` not.
    /// Taken for a whole runtime, every install after it failed with `couldn't run pnpm`.
    #[test]
    fn a_runtime_without_corepack_is_not_whole() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(bin.join("node"), "").expect("node");
        assert!(!is_whole_runtime(dir.path()));

        // `corepack` is a link into `lib/`; one whose target hasn't arrived doesn't count.
        let target = dir
            .path()
            .join("lib/node_modules/corepack/dist/corepack.js");
        std::os::unix::fs::symlink(&target, bin.join("corepack")).expect("link");
        assert!(!is_whole_runtime(dir.path()));

        std::fs::create_dir_all(target.parent().expect("a parent")).expect("lib");
        std::fs::write(&target, "").expect("corepack.js");
        assert!(is_whole_runtime(dir.path()));
    }

    const Z2M: Package = Package {
        name: "zigbee2mqtt",
        title: "Zigbee2MQTT",
        dir: "z2m",
        project: "irori-zigbee2mqtt",
        entry: "index.js",
        allow_builds: &["unix-dgram"],
        decline_builds: &["@stoprocent/noble"],
        lock: Lock {
            version: "2.6.2",
            manifest: r#"{"name":"irori-zigbee2mqtt","private":true,"packageManager":"pnpm@11.0.0+sha512.aa","dependencies":{"zigbee2mqtt":"2.6.2"}}"#,
            workspace: "allowBuilds:\n  \"@stoprocent/noble\": false\n  \"unix-dgram\": true\n",
            lockfile: "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      zigbee2mqtt:\n        specifier: 2.6.2\n        version: 2.6.2\n\npackages:\n\n  zigbee2mqtt@2.6.2:\n    resolution: {integrity: sha512-aa==}\n",
        },
    };

    /// A `corepack` that writes down how it was called, and installs the version it was asked
    /// for: the one in `package.json`, or the one on its command line.
    fn stand_in(base: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = base.join("corepack");
        std::fs::write(
            &path,
            r#"#!/bin/sh
echo "$* CI=$CI" >> ../calls
version=$(sed -n 's/.*"zigbee2mqtt":"\([^"]*\)".*/\1/p' package.json)
for word in "$@"; do case "$word" in zigbee2mqtt@*) version=${word#zigbee2mqtt@};; esac; done
mkdir -p node_modules/zigbee2mqtt
echo "{\"version\":\"$version\"}" > node_modules/zigbee2mqtt/package.json
touch node_modules/zigbee2mqtt/index.js
"#,
        )
        .expect("written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("runs");
        path
    }

    #[tokio::test]
    async fn the_default_version_comes_from_its_lockfile_and_another_one_does_not() {
        let base = tempfile::tempdir().expect("a temp dir");
        let base = base.path();
        let corepack = stand_in(base);
        let project = base.join("z2m");
        let read = |name: &str| std::fs::read_to_string(project.join(name)).expect(name);
        let installed = || version_from_package_json(&base.join(Z2M.package_dir()));
        let last_call = || {
            let calls = std::fs::read_to_string(base.join("calls")).expect("calls");
            (
                calls.lines().count(),
                calls.lines().last().map(str::to_owned),
            )
        };
        let locked = Some("pnpm install --frozen-lockfile CI=true".to_owned());

        Z2M.ensure_in(base, &corepack, None)
            .await
            .expect("installs");
        assert_eq!(last_call(), (1, locked.clone()));
        assert_eq!(read("pnpm-lock.yaml"), Z2M.lock.lockfile);
        assert_eq!(installed().as_deref(), Some("2.6.2"));

        // It's there, so nothing runs, named or not.
        for version in [None, Some("2.6.2")] {
            Z2M.ensure_in(base, &corepack, version)
                .await
                .expect("there");
        }
        assert_eq!(last_call().0, 1);

        Z2M.ensure_in(base, &corepack, Some("2.7.0"))
            .await
            .expect("installs");
        let (_, call) = last_call();
        let call = call.expect("a call");
        assert!(
            call.starts_with("pnpm add --save-exact zigbee2mqtt@2.7.0 --allow-build=unix-dgram"),
            "{call}"
        );
        assert_eq!(installed().as_deref(), Some("2.7.0"));
        // Without a version in the settings, what is there stays.
        Z2M.ensure_in(base, &corepack, None).await.expect("there");
        assert_eq!(last_call().0, 2);

        // Back to the default, with the lockfile whatever pnpm made of it meanwhile.
        std::fs::write(project.join("pnpm-lock.yaml"), "changed").expect("written");
        Z2M.ensure_in(base, &corepack, Some("2.6.2"))
            .await
            .expect("installs");
        assert_eq!(last_call(), (3, locked));
        assert_eq!(read("pnpm-lock.yaml"), Z2M.lock.lockfile);
        assert_eq!(installed().as_deref(), Some("2.6.2"));
    }

    #[test]
    fn a_lockfile_that_does_not_belong_to_the_version_is_noticed() {
        assert_eq!(Z2M.check_lock(), Ok(()));
        let with = |change: fn(&mut Lock)| {
            let mut package = Z2M;
            change(&mut package.lock);
            package.check_lock().expect_err("noticed")
        };
        assert!(with(|lock| lock.version = "2.7.0").contains("package.json"));
        // The version was changed in both other places, and the lockfile forgotten.
        let forgotten = with(|lock| {
            lock.version = "2.7.0";
            lock.manifest = r#"{"name":"irori-zigbee2mqtt","packageManager":"pnpm@11.0.0+sha512.aa","dependencies":{"zigbee2mqtt":"2.7.0"}}"#;
        });
        assert!(forgotten.contains("is for 2.6.2, not 2.7.0"), "{forgotten}");
        assert!(with(|lock| lock.workspace = "").contains("allowBuilds"));
        let elsewhere = with(|lock| {
            lock.lockfile = "specifier: 2.6.2\nresolution: {type: git, commit: aa}\n";
        });
        assert!(elsewhere.contains("without a checksum"), "{elsewhere}");
    }

    #[test]
    fn a_pinned_version_is_a_version_and_not_an_npm_spec() {
        for good in ["2.6.2", "2", "2.6.2-rc.1", "1.42.0-dev-3"] {
            assert_eq!(checked_version(good, "Zigbee2MQTT"), Ok(good), "{good}");
        }
        // Every one of these is a spec npm would happily install *something* from.
        for bad in [
            "latest",
            "npm:evil@1.0.0",
            "https://example.com/z2m.tgz",
            "github:someone/zigbee2mqtt",
            "../../../etc",
            "2.6.2 --allow-build=anything",
            "",
        ] {
            let refused = checked_version(bad, "Matter server").expect_err(bad);
            assert!(refused.contains("Matter server version"), "{refused}");
        }
    }

    #[test]
    fn known_platforms_map_to_nodejs_orgs_own_names() {
        // Only meaningfully checks the current CI/dev platform, but that's the one that matters
        // for "does this build's own tests still make sense here."
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!(platform_target(), Ok("darwin-arm64"));
        }
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(platform_target(), Ok("linux-x64"));
        }
    }

    #[test]
    fn entry_paths_hang_off_this_processs_own_package_directory() {
        let here = std::env::current_dir().expect("a working directory");
        assert_eq!(node_binary(), here.join("runtime/bin/node"));
        assert_eq!(
            Z2M.entry(),
            Path::new("z2m/node_modules/zigbee2mqtt/index.js")
        );
    }

    /// [`Package::ensure`] runs `corepack` with `current_dir` set to the package's folder, which
    /// is where both the program path and the `PATH` it's given are resolved — `runtime/bin`
    /// relative means `z2m/runtime/bin`, so `corepack` is never found and nothing can install.
    #[test]
    fn node_is_named_absolutely_so_a_child_run_from_elsewhere_still_finds_it() {
        assert!(node_bin_dir().is_absolute(), "{:?}", node_bin_dir());
        assert!(corepack_binary().is_absolute());
        let path = path_with_managed_node();
        let path = path.to_string_lossy().into_owned();
        let first = path.split(':').next().expect("split yields one part");
        assert!(Path::new(first).is_absolute(), "{first}");
    }

    /// Without both files pnpm installs into whichever project it finds further up the tree and
    /// reports success, leaving the folder empty.
    #[tokio::test]
    async fn the_install_directory_is_its_own_project_and_keeps_what_pnpm_wrote_there() {
        let dir = tempfile::tempdir().expect("can create a temp dir");
        claim_as_own_project(dir.path(), &Z2M)
            .await
            .expect("can claim");
        let manifest = std::fs::read_to_string(dir.path().join("package.json"))
            .expect("package.json was written");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest).expect("package.json is JSON");
        assert_eq!(manifest["name"], "irori-zigbee2mqtt");
        assert_eq!(manifest["packageManager"], "pnpm@11.0.0+sha512.aa");
        assert!(dir.path().join("pnpm-workspace.yaml").is_file());

        let approvals = "allowBuilds:\n  unix-dgram: true\n";
        std::fs::write(dir.path().join("pnpm-workspace.yaml"), approvals).expect("can write");
        claim_as_own_project(dir.path(), &Z2M)
            .await
            .expect("can claim again");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("pnpm-workspace.yaml")).expect("still there"),
            approvals
        );
    }

    /// The Matter server's Bluetooth parts are declined in writing, scoped names quoted, so pnpm
    /// installs without asking about them.
    #[tokio::test]
    async fn builds_are_decided_before_the_first_install() {
        let dir = tempfile::tempdir().expect("can create a temp dir");
        claim_as_own_project(dir.path(), &Z2M)
            .await
            .expect("can claim");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("pnpm-workspace.yaml")).expect("written"),
            "allowBuilds:\n  \"@stoprocent/noble\": false\n  \"unix-dgram\": true\n"
        );
    }

    #[test]
    fn reads_the_version_field_out_of_an_installed_packages_package_json() {
        let dir = tempfile::tempdir().expect("can create a temp dir");
        std::fs::write(
            dir.path().join("package.json"),
            br#"{"name": "zigbee2mqtt", "version": "2.1.0"}"#,
        )
        .expect("can write package.json");
        assert_eq!(
            version_from_package_json(dir.path()),
            Some("2.1.0".to_owned())
        );
    }

    #[test]
    fn no_installed_package_json_is_none_not_an_error() {
        let dir = tempfile::tempdir().expect("can create a temp dir");
        assert_eq!(version_from_package_json(dir.path()), None);
    }

    #[test]
    fn finds_the_matching_line_in_a_shasums_file() {
        let sums = "\
            aaaa1111  node-v24.21.0-darwin-arm64.tar.gz\n\
            bbbb2222  node-v24.21.0-linux-x64.tar.gz\n";
        assert_eq!(
            find_checksum(sums, "node-v24.21.0-linux-x64.tar.gz"),
            Some("bbbb2222".to_owned())
        );
        assert_eq!(find_checksum(sums, "node-v24.21.0-win-x64.zip"), None);
    }
}
