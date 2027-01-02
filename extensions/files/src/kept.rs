//! What a mistake is undone from: earlier versions of changed files, and the bin of deleted ones.
//!
//! In the extension's own data folder, readable by Irori's user only: `kept.json` lists what
//! there is, and `kept/<id>` holds each file. Both kinds have a limit on age and on size, each
//! its own, so large deleted files don't push out the versions of small ones.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How long something is kept.
pub const DAYS: i64 = 30;
/// How many versions are kept of one file.
pub const VERSIONS: usize = 30;
/// The most bytes of each kind.
const MOST_BYTES: u64 = 100 * 1024 * 1024;

const LIST: &str = "kept.json";
const FOLDER: &str = "kept";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// What a file held before it was changed.
    Version,
    /// A file that was deleted.
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub id: String,
    /// Where the file was, from the config folder.
    pub path: String,
    pub kind: Kind,
    /// When it was changed or deleted, in seconds since 1970.
    pub at: i64,
    pub size: u64,
    /// The file's permissions. None for one kept before they were.
    #[serde(default)]
    pub mode: Option<u32>,
}

#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    /// Oldest first.
    list: Vec<Kept>,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let cannot = |e: std::io::Error| format!("cannot use {}: {e}", dir.display());
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join(FOLDER))
            .map_err(cannot)?;
        let file = dir.join(LIST);
        let list = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, "the list of kept files can't be read; starting a new one");
                let _ = fs::rename(&file, dir.join("kept.json.unreadable"));
                Vec::new()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(cannot(e)),
        };
        Ok(Self {
            dir: dir.to_owned(),
            list,
        })
    }

    /// Keeps `bytes`, which were at `path` with the permissions `mode`, and lets go of what is past
    /// the limits. Answers the id it is kept under.
    pub fn keep(
        &mut self,
        kind: Kind,
        path: &str,
        bytes: &[u8],
        mode: u32,
        now: i64,
    ) -> Result<String, String> {
        let id = crate::random_id()?;
        write_private(&self.file(&id), bytes)?;
        self.list.push(Kept {
            id: id.clone(),
            path: path.to_owned(),
            kind,
            at: now,
            size: bytes.len() as u64,
            mode: Some(mode),
        });
        self.trim(now);
        self.save()?;
        Ok(id)
    }

    /// The versions of the file at `path`, newest first.
    pub fn versions(&self, path: &str) -> Vec<Kept> {
        self.newest_first(|kept| kept.kind == Kind::Version && kept.path == path)
    }

    /// The bin, newest first.
    pub fn deleted(&self) -> Vec<Kept> {
        self.newest_first(|kept| kept.kind == Kind::Deleted)
    }

    fn newest_first(&self, wanted: impl Fn(&Kept) -> bool) -> Vec<Kept> {
        self.list
            .iter()
            .rev()
            .filter(|kept| wanted(kept))
            .cloned()
            .collect()
    }

    pub fn find(&self, id: &str) -> Option<&Kept> {
        self.list.iter().find(|kept| kept.id == id)
    }

    pub fn get(&self, id: &str) -> Result<(Kept, Vec<u8>), String> {
        // Found in the list first: an id from the page is never made into a path by itself.
        let kept = self.find(id).ok_or("this is no longer kept")?;
        let bytes = fs::read(self.file(&kept.id))
            .map_err(|e| format!("the kept file can't be read: {e}"))?;
        Ok((kept.clone(), bytes))
    }

    /// Lets go of one for good.
    pub fn forget(&mut self, id: &str) -> Result<(), String> {
        let Some(at) = self.list.iter().position(|kept| kept.id == id) else {
            return Ok(());
        };
        remove(&self.file(&self.list[at].id))?;
        self.list.remove(at);
        self.save()
    }

    /// The file or folder at `from` is now at `to`, and its versions with it. A deleted file that
    /// was at `from` was another one, and stays as it was; one deleted from inside a folder goes
    /// back to where the folder is now.
    pub fn renamed(&mut self, from: &str, to: &str) -> Result<(), String> {
        let inside = format!("{from}/");
        for kept in &mut self.list {
            if kept.path == from {
                if kept.kind == Kind::Version {
                    kept.path = to.to_owned();
                }
            } else if let Some(rest) = kept.path.strip_prefix(&inside) {
                kept.path = format!("{to}/{rest}");
            }
        }
        self.save()
    }

    /// Lets go of what is too old, of all but the newest versions of each file, and of the oldest
    /// of each kind while together they are too large. What was kept last always stays.
    pub fn trim(&mut self, now: i64) {
        let oldest = now - DAYS * 24 * 60 * 60;
        let mut stays = Vec::with_capacity(self.list.len());
        let mut versions = std::collections::HashMap::<String, usize>::new();
        let mut bytes = [0u64; 2];
        for (nth, kept) in std::mem::take(&mut self.list).into_iter().rev().enumerate() {
            let used = &mut bytes[usize::from(kept.kind == Kind::Deleted)];
            let too_many = kept.kind == Kind::Version && {
                let count = versions.entry(kept.path.clone()).or_default();
                *count += 1;
                *count > VERSIONS
            };
            let fits = used.saturating_add(kept.size) <= MOST_BYTES;
            if nth == 0 || (kept.at >= oldest && !too_many && fits) {
                *used += kept.size;
                stays.push(kept);
            } else if let Err(error) = remove(&self.file(&kept.id)) {
                tracing::warn!("{error}");
                // Listed until it is really gone.
                stays.push(kept);
            }
        }
        stays.reverse();
        self.list = stays;
    }

    /// [`Store::trim`] when nothing was just kept: age alone may have changed what stays.
    pub fn tidy(&mut self, now: i64) {
        let before = self.list.len();
        self.trim(now);
        if self.list.len() != before
            && let Err(error) = self.save()
        {
            tracing::warn!("{error}");
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(FOLDER).join(id)
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_vec(&self.list).map_err(|e| e.to_string())?;
        write_private(&self.dir.join(LIST), &text)
    }
}

fn remove(file: &Path) -> Result<(), String> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("a kept file can't be removed: {e}"))
        }
        _ => Ok(()),
    }
}

/// Writes a file that only Irori's user can read, whole or not at all.
fn write_private(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let beside = file.with_extension("writing");
    let written = (|| {
        let _ = fs::remove_file(&beside);
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&beside)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        fs::rename(&beside, file)
    })();
    written.map_err(|e: std::io::Error| {
        let _ = fs::remove_file(&beside);
        format!("the earlier version could not be kept, so nothing was changed: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn versions_are_limited_in_number_and_age() -> Result<(), String> {
        let dir = tempfile::tempdir().expect("a folder");
        let mut store = Store::open(dir.path())?;
        for nth in 0..40 {
            store.keep(
                Kind::Version,
                "a.txt",
                format!("{nth}").as_bytes(),
                0o600,
                nth,
            )?;
        }
        store.keep(Kind::Version, "b.txt", b"b", 0o600, 40)?;
        assert_eq!(store.versions("a.txt").len(), VERSIONS);
        assert_eq!(store.get(&store.versions("a.txt")[0].id)?.1, b"39");
        store.keep(Kind::Deleted, "c.txt", b"c", 0o600, 40 + 31 * DAY)?;
        assert!(store.versions("a.txt").is_empty() && store.versions("b.txt").is_empty());
        // Nothing is left behind on disk, and it is the same when read again.
        let files = fs::read_dir(dir.path().join(FOLDER))
            .expect("the folder")
            .count();
        assert_eq!(files, 1);
        assert_eq!(Store::open(dir.path())?.deleted().len(), 1);
        Ok(())
    }

    #[test]
    fn a_large_bin_does_not_push_out_versions() -> Result<(), String> {
        let dir = tempfile::tempdir().expect("a folder");
        let mut store = Store::open(dir.path())?;
        store.keep(Kind::Version, "a.txt", b"a", 0o600, 0)?;
        let large = vec![0; 30 * 1024 * 1024];
        for nth in 1..=4 {
            store.keep(Kind::Deleted, &format!("{nth}.bin"), &large, 0o600, nth)?;
        }
        assert_eq!(store.versions("a.txt").len(), 1);
        let bin: Vec<String> = store.deleted().into_iter().map(|kept| kept.path).collect();
        assert_eq!(bin, ["4.bin", "3.bin", "2.bin"]);
        Ok(())
    }

    #[test]
    fn versions_follow_a_rename_and_are_private() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("a folder");
        let mut store = Store::open(dir.path())?;
        store.keep(Kind::Version, "old/a.txt", b"a", 0o600, 0)?;
        store.keep(Kind::Version, "older/a.txt", b"b", 0o600, 0)?;
        store.renamed("old", "new")?;
        assert_eq!(store.versions("new/a.txt").len(), 1);
        assert_eq!(store.versions("older/a.txt").len(), 1);
        let id = &store.versions("new/a.txt")[0].id;
        for file in [store.file(id), dir.path().join(LIST)] {
            let mode = fs::metadata(&file).expect("the file").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", file.display());
        }
        assert!(store.get("../kept.json").is_err());
        Ok(())
    }
}
