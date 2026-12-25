//! Gets Cloudflare's `cloudflared`: one release, downloaded once from Cloudflare's GitHub into
//! the extension's own package directory, and checked against the SHA-256 written here before any
//! of it is unpacked, made executable or run.
//!
//! The checksums are in this file rather than fetched beside the download, so a release that was
//! replaced after this was written is refused. `cloudflared` doesn't update itself (`tunnel.rs`
//! turns that off): a newer one comes with a new version of this extension.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::process::Command;

/// The release this extension runs.
///
/// To raise it: take the version from the release's page
/// (<https://github.com/cloudflare/cloudflared/releases>), and for each build the SHA-256 digest
/// that GitHub shows beside the file, or `sha256sum` of the download. Not the checksums in the
/// release notes: for macOS they are of the program inside the archive, not of the `.tgz` checked
/// here. Then raise the extension's version.
pub const VERSION: &str = "2026.12.2";

/// Where a download is kept until it is known to be good.
const PARTIAL: &str = "cloudflared.partial";

/// One of the files of the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Build {
    os: &'static str,
    arch: &'static str,
    file: &'static str,
    sha256: &'static str,
}

const BUILDS: [Build; 4] = [
    Build {
        os: "linux",
        arch: "x86_64",
        file: "cloudflared-linux-amd64",
        sha256: "758796d8fdea3c095a6899865e50a7a80b99d12d63a6e0e881ac14dcb1da51c2",
    },
    Build {
        os: "linux",
        arch: "aarch64",
        file: "cloudflared-linux-arm64",
        sha256: "4dcab96c353485a9b7f3919c2762f2875560553469460c821a696b6f16e2d947",
    },
    Build {
        os: "macos",
        arch: "x86_64",
        file: "cloudflared-darwin-amd64.tgz",
        sha256: "f64432dc7b116f78f70853900cc2bb2fd8bc2d9b38acd704b23dcdce2cacfa97",
    },
    Build {
        os: "macos",
        arch: "aarch64",
        file: "cloudflared-darwin-arm64.tgz",
        sha256: "9a01239dc2fbdb1af4b7ea7230db612069ae2e6a2ca4466ee70e18b04b7156e3",
    },
];

fn build_for(os: &str, arch: &str) -> Result<Build, String> {
    BUILDS
        .into_iter()
        .find(|build| build.os == os && build.arch == arch)
        .ok_or_else(|| {
            format!(
                "this extension has no cloudflared for {os}/{arch}; it supports Linux and macOS \
                 on x86_64 and arm64"
            )
        })
}

/// The program in `dir`, named by its version: another version there is another file.
pub fn program(dir: &Path) -> PathBuf {
    dir.join(format!("cloudflared-{VERSION}"))
}

/// The checksum of [`program`], written once it was in place.
fn checksum(dir: &Path) -> PathBuf {
    dir.join(format!("cloudflared-{VERSION}.sha256"))
}

/// Whether [`program`] is there, and still what was put there. One that a power cut left empty or
/// cut short, or with no checksum, isn't: it is downloaded again.
pub async fn installed(dir: &Path) -> bool {
    let (program, checksum) = (program(dir), checksum(dir));
    let (Ok(program), Ok(checksum)) = (
        tokio::fs::read(program).await,
        tokio::fs::read_to_string(checksum).await,
    ) else {
        return false;
    };
    tokio::task::spawn_blocking(move || sha256_of(&program) == checksum.trim())
        .await
        .unwrap_or(false)
}

fn sha256_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Downloads, checks and puts in place the program in `dir`. Dropping the future stops the
/// download; what it leaves is cleared by the next one.
pub async fn install(dir: &Path) -> Result<(), String> {
    let build = build_for(std::env::consts::OS, std::env::consts::ARCH)?;
    let partial = dir.join(PARTIAL);
    let _ = tokio::fs::remove_dir_all(&partial).await;
    tokio::fs::create_dir_all(&partial)
        .await
        .map_err(|e| format!("could not create {}: {e}", partial.display()))?;
    let downloaded = partial.join(build.file);
    let url = format!(
        "https://github.com/cloudflare/cloudflared/releases/download/{VERSION}/{}",
        build.file
    );
    tracing::info!(%url, "downloading cloudflared (only needed once for each version)");
    run(
        Command::new("curl")
            // Redirects are followed (GitHub sends every download elsewhere), over https only.
            .args(["--fail", "--location", "--silent", "--show-error"])
            .args(["--proto", "=https", "--proto-redir", "=https"])
            // A download that stalls fails rather than waiting for ever.
            .args(["--connect-timeout", "20"])
            .args(["--speed-limit", "1000", "--speed-time", "60"])
            .arg("--output")
            .arg(&downloaded)
            .arg(&url),
        "curl (downloading cloudflared)",
    )
    .await?;
    let result = put_in_place(dir, &downloaded, build.sha256).await;
    let _ = tokio::fs::remove_dir_all(&partial).await;
    result?;
    clear_others(dir).await;
    tracing::info!(version = VERSION, "cloudflared is ready");
    Ok(())
}

/// Checks the download, then unpacks it if it is an archive, and moves it to its name.
async fn put_in_place(dir: &Path, downloaded: &Path, sha256: &str) -> Result<(), String> {
    let bytes = tokio::fs::read(downloaded)
        .await
        .map_err(|e| format!("could not read {}: {e}", downloaded.display()))?;
    let actual = sha256_of(&bytes);
    if actual != sha256 {
        return Err(format!(
            "the downloaded cloudflared {VERSION} is not the expected file and was deleted: its \
             SHA-256 is {actual}, not {sha256}"
        ));
    }
    let mut ready = downloaded.to_path_buf();
    if downloaded.extension().is_some_and(|ext| ext == "tgz") {
        let into = downloaded.with_file_name("unpacked");
        tokio::fs::create_dir_all(&into)
            .await
            .map_err(|e| format!("could not create {}: {e}", into.display()))?;
        run(
            Command::new("tar")
                .arg("xzf")
                .arg(downloaded)
                .arg("-C")
                .arg(&into)
                .arg("cloudflared"),
            "tar (unpacking cloudflared)",
        )
        .await?;
        ready = into.join("cloudflared");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        tokio::fs::set_permissions(&ready, std::fs::Permissions::from_mode(0o755))
            .await
            .map_err(|e| format!("could not make cloudflared executable: {e}"))?;
    }
    // On the disk before it has its name, and the checksum last: whatever a power cut leaves,
    // `installed` can tell.
    let kept = tokio::fs::read(&ready)
        .await
        .map_err(|e| format!("could not read {}: {e}", ready.display()))?;
    let place = async {
        tokio::fs::File::open(&ready).await?.sync_all().await?;
        tokio::fs::rename(&ready, program(dir)).await?;
        tokio::fs::write(checksum(dir), sha256_of(&kept)).await
    };
    place
        .await
        .map_err(|e| format!("could not move cloudflared into place: {e}"))
}

/// Deletes the versions before this one: an update of the extension carries over what the old
/// one downloaded.
async fn clear_others(dir: &Path) {
    let keep = [program(dir), checksum(dir)];
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let ours = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("cloudflared-"))
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()));
        if ours && !keep.contains(&entry.path()) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

async fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("could not run {what}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{what} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_machine_irori_is_built_for_has_a_build() {
        for os in ["linux", "macos"] {
            for arch in ["x86_64", "aarch64"] {
                let build = build_for(os, arch).expect("a build");
                assert_eq!(build.sha256.len(), 64);
                assert!(build.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        assert!(build_for("windows", "x86_64").is_err());
    }

    /// A file that isn't the one expected never gets the name that is run.
    #[tokio::test]
    async fn a_file_with_another_checksum_is_refused() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let downloaded = dir.path().join("cloudflared-linux-amd64");
        std::fs::write(&downloaded, "something else").expect("written");
        let error = put_in_place(dir.path(), &downloaded, BUILDS[0].sha256)
            .await
            .expect_err("refused");
        assert!(error.contains("not the expected file"), "{error}");
        assert!(!installed(dir.path()).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checked_file_is_made_the_program_and_older_ones_go() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("a temp dir");
        for name in ["cloudflared-2025.1.0", "cloudflared-notes"] {
            std::fs::write(dir.path().join(name), "old").expect("written");
        }
        let downloaded = dir.path().join("download");
        std::fs::write(&downloaded, "hello").expect("written");
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        put_in_place(dir.path(), &downloaded, hello)
            .await
            .expect("in place");
        clear_others(dir.path()).await;
        assert!(installed(dir.path()).await);
        let mode = std::fs::metadata(program(dir.path()))
            .expect("there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(!dir.path().join("cloudflared-2025.1.0").exists());
        assert!(dir.path().join("cloudflared-notes").exists(), "not ours");

        // Cut short, or never given its checksum: downloaded again, not run.
        std::fs::write(program(dir.path()), "hel").expect("written");
        assert!(!installed(dir.path()).await);
        std::fs::write(program(dir.path()), "hello").expect("written");
        assert!(installed(dir.path()).await);
        std::fs::remove_file(checksum(dir.path())).expect("removed");
        assert!(!installed(dir.path()).await);
    }
}
