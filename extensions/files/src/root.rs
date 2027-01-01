//! The config folder, opened once, and everything in it reached from there.
//!
//! A path is walked one part at a time: each folder is opened from the one before it, and no link
//! is followed. So a path can't lead out of the config folder, whatever the names in it are and
//! whatever changes on disk meanwhile. The checks are made on what was opened, not on the text of
//! the path: file managers that checked only the text let a link lead to a forbidden file
//! (GHSA-w8fw-cw5v-v789).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use serde::Serialize;

use crate::rules::{self, Access, SECRETS};

/// The largest file read, written or moved to the bin.
pub const LARGEST: u64 = 25 * 1024 * 1024;

/// The most entries listed of one folder.
const MOST_LISTED: usize = 2000;

/// The most entries looked at before a folder is renamed.
const MOST_SEARCHED: usize = 10_000;

const NOT_THERE: &str = "there is no such file or folder";
const LOCKED: &str = "this holds passwords or keys, so it can't be opened or changed here";

/// Which file on which disk: the same for every name a file has.
type Identity = (u64, u64);

/// One line of a folder's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub access: Access,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Whether there are more than are listed.
    pub more: bool,
}

/// A file that was opened and may be read.
#[derive(Debug)]
pub struct Opened {
    file: File,
    pub access: Access,
    pub size: u64,
    pub modified: i64,
    /// The part of `modified` below a second.
    nanos: i64,
    pub mode: u32,
    identity: Identity,
}

impl Opened {
    /// The whole file.
    pub fn bytes(&mut self) -> Result<Vec<u8>, String> {
        if self.size > LARGEST {
            return Err(too_large());
        }
        self.file.seek(SeekFrom::Start(0)).map_err(said)?;
        let mut bytes = Vec::new();
        // One more than allowed: the file may be growing.
        (&mut self.file)
            .take(LARGEST + 1)
            .read_to_end(&mut bytes)
            .map_err(said)?;
        if bytes.len() as u64 > LARGEST {
            return Err(too_large());
        }
        Ok(bytes)
    }

    /// Up to `most` bytes from `offset`.
    pub fn part(&mut self, offset: u64, most: u64) -> Result<Vec<u8>, String> {
        self.file.seek(SeekFrom::Start(offset)).map_err(said)?;
        let mut bytes = Vec::new();
        (&mut self.file)
            .take(most)
            .read_to_end(&mut bytes)
            .map_err(said)?;
        Ok(bytes)
    }

    /// Changes whenever the file does, so parts of two versions are never put together.
    pub fn mark(&self) -> String {
        let (disk, number) = self.identity;
        format!(
            "{disk}-{number}-{}-{}.{}",
            self.size, self.modified, self.nanos
        )
    }
}

/// The config folder.
#[derive(Debug)]
pub struct Root {
    dir: OwnedFd,
    /// Irori's data folder, when it is known: hidden should it be inside the config folder.
    data: Option<Identity>,
    /// Every folder on the way to the data folder: under another name, Irori would no longer find
    /// it, and would start with an empty one.
    above_data: Vec<Identity>,
}

impl Root {
    pub fn open(config: &Path, data: Option<&Path>) -> Result<Self, String> {
        let dir = rustix::fs::open(
            config,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| format!("cannot open the config folder {}: {e}", config.display()))?;
        let above_data = data.map(above).unwrap_or_default();
        let data = data
            .and_then(|data| rustix::fs::stat(data).ok())
            .map(|stat| identity(&stat));
        let root = Self {
            dir,
            data,
            above_data,
        };
        let own = rustix::fs::fstat(&root.dir).map_err(said)?;
        if root.data == Some(identity(&own)) {
            return Err(
                "the config folder is also Irori's data folder, which holds its database and \
                 keys, so its files can't be shown"
                    .to_owned(),
            );
        }
        Ok(root)
    }

    /// Opens the folder at `parts`. Only names that are really in the list of their folder
    /// count: a disk that ignores case or accents would open others too, past the rules.
    fn folder(&self, parts: &[String]) -> Result<OwnedFd, String> {
        let mut dir = self.dir.try_clone().map_err(said)?;
        for (depth, part) in parts.iter().enumerate() {
            match rules::access(&parts[..=depth], true) {
                Access::Hidden => return Err(NOT_THERE.to_owned()),
                Access::Locked => return Err(LOCKED.to_owned()),
                _ => {}
            }
            if !names(&dir)?.contains(part) {
                return Err(NOT_THERE.to_owned());
            }
            dir = rustix::fs::openat(
                &dir,
                part.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(unopened)?;
            if self.is_data(&rustix::fs::fstat(&dir).map_err(said)?) {
                return Err(NOT_THERE.to_owned());
            }
        }
        Ok(dir)
    }

    fn is_data(&self, stat: &rustix::fs::Stat) -> bool {
        self.data == Some(identity(stat))
    }

    /// What the rules allow for a folder, once it is known which one it is.
    fn folder_access(&self, parts: &[String], stat: &rustix::fs::Stat) -> Access {
        let access = rules::access(parts, true);
        if self.above_data.contains(&identity(stat)) {
            return access.min(Access::Edit);
        }
        access
    }

    /// The secrets file itself, through a link if it is one: its other names are locked as well.
    fn secrets(&self) -> Option<Identity> {
        rustix::fs::statat(&self.dir, SECRETS, AtFlags::empty())
            .ok()
            .map(|stat| identity(&stat))
    }

    /// Whether `bytes` are the secrets file's: a copy of it, whatever it is called.
    fn copies_secrets(&self, bytes: &[u8]) -> bool {
        let Ok(file) = rustix::fs::openat(
            &self.dir,
            SECRETS,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return false;
        };
        let mut secrets = Vec::new();
        let read = File::from(file)
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut secrets);
        read.is_ok() && !secrets.is_empty() && secrets == bytes
    }

    pub fn list(&self, parts: &[String]) -> Result<Listing, String> {
        let dir = self.folder(parts)?;
        let secrets = self.secrets();
        let mut entries = Vec::new();
        for name in names(&dir)? {
            let Ok(stat) = rustix::fs::statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            else {
                // Gone since the folder was read.
                continue;
            };
            let folder = match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => true,
                FileType::RegularFile => false,
                // A link, or a device: not shown, as it can't be opened.
                _ => continue,
            };
            let mut path = parts.to_vec();
            path.push(name.clone());
            let mut access = if folder {
                self.folder_access(&path, &stat)
            } else {
                rules::access(&path, false)
            };
            if secrets == Some(identity(&stat)) {
                access = access.min(Access::Locked);
            }
            if access == Access::Hidden || self.is_data(&stat) {
                continue;
            }
            entries.push(Entry {
                name,
                folder,
                access,
                size: if folder { 0 } else { size(&stat) },
                modified: modified(&stat),
            });
        }
        entries.sort_by_key(|entry| (!entry.folder, rules::fold(&entry.name), entry.name.clone()));
        let more = entries.len() > MOST_LISTED;
        entries.truncate(MOST_LISTED);
        Ok(Listing { entries, more })
    }

    /// Opens a file to read it.
    pub fn file(&self, parts: &[String]) -> Result<Opened, String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        let dir = self.folder(parents)?;
        self.file_in(&dir, parts, name)
    }

    fn file_in(&self, dir: &OwnedFd, parts: &[String], name: &str) -> Result<Opened, String> {
        let access = rules::access(parts, false);
        match access {
            Access::Hidden => return Err(NOT_THERE.to_owned()),
            Access::Locked => return Err(LOCKED.to_owned()),
            _ => {}
        }
        if !names(dir)?.iter().any(|there| there == name) {
            return Err(NOT_THERE.to_owned());
        }
        // Without waiting: opening a named pipe would otherwise stop here for good.
        let file = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(unopened)?;
        let stat = rustix::fs::fstat(&file).map_err(said)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err("this is not a file".to_owned());
        }
        if self.secrets() == Some(identity(&stat)) {
            return Err(LOCKED.to_owned());
        }
        let mut opened = Opened {
            file: File::from(file),
            access,
            size: size(&stat),
            modified: modified(&stat),
            mode: wide::<_, u32>(stat.st_mode) & 0o777,
            nanos: wide(stat.st_mtime_nsec),
            identity: identity(&stat),
        };
        // As long as the secrets file: read it, to see whether it is a copy.
        let as_long = rustix::fs::statat(&self.dir, SECRETS, AtFlags::empty())
            .is_ok_and(|secrets| size(&secrets) == opened.size);
        if as_long && opened.size <= LARGEST {
            let bytes = opened.bytes()?;
            if self.copies_secrets(&bytes) {
                return Err(LOCKED.to_owned());
            }
        }
        // Automations lists a flow file it can't read, but has no way to remove one.
        if access == Access::Edit
            && rules::is_flow(parts)
            && opened.size <= LARGEST
            && !is_readable_flow(name, &opened.bytes()?)
        {
            opened.access = Access::Full;
        }
        Ok(opened)
    }

    /// What is at `parts` now, for a write that may replace it: nothing, or a file that may be
    /// changed.
    pub fn replaced(&self, parts: &[String]) -> Result<Option<Opened>, String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        writable(rules::access(parts, false))?;
        let dir = self.folder(parents)?;
        match rustix::fs::statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => {
                rules::new_name(name)?;
                rules::right_kind(parts, false)?;
                Ok(None)
            }
            Err(e) => Err(said(e)),
            Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => self.file_in(&dir, parts, name).map(Some),
                FileType::Directory => Err("a folder already has this name".to_owned()),
                _ => {
                    Err("a link already has this name, and links can't be changed here".to_owned())
                }
            },
        }
    }

    /// Writes the file at `parts`, whole or not at all: beside it first, then in its place.
    /// `before` is what [`Root::replaced`] found; a file that has appeared or changed since is
    /// left as it is. A replaced file keeps its permissions, and a new one gets `mode`, or those
    /// any program would give it.
    pub fn write(
        &self,
        parts: &[String],
        bytes: &[u8],
        before: Option<&Opened>,
        mode: Option<u32>,
    ) -> Result<(), String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        writable(rules::access(parts, false))?;
        if self.copies_secrets(bytes) {
            return Err("this is a copy of secrets.toml, which can't be stored here".to_owned());
        }
        let dir = self.folder(parents)?;
        let beside = format!(".{}.irori-files", crate::random_id()?);
        // Closed to others until its own permissions are set.
        let set = before.map(|before| before.mode).or(mode);
        let first = if set.is_some() { 0o600 } else { 0o666 };
        let file = rustix::fs::openat(
            &dir,
            beside.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(first),
        )
        .map_err(said)?;
        let mut file = File::from(file);
        let written = (|| {
            if let Some(mode) = set {
                use std::os::unix::fs::PermissionsExt as _;
                file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))
                    .map_err(said)?;
            }
            file.write_all(bytes).map_err(said)?;
            // Before the rename: a power cut must not leave an empty file in place of the old.
            file.sync_all().map_err(said)?;
            match before {
                None => rename_new(&dir, &beside, name),
                Some(before) => {
                    if self.file_in(&dir, parts, name)?.mark() != before.mark() {
                        return Err(crate::CHANGED.to_owned());
                    }
                    rustix::fs::renameat(&dir, beside.as_str(), &dir, name.as_str()).map_err(said)
                }
            }
        })();
        if written.is_err() {
            let _ = rustix::fs::unlinkat(&dir, beside.as_str(), AtFlags::empty());
        }
        written
    }

    pub fn make_folder(&self, parts: &[String]) -> Result<(), String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        writable(rules::access(parts, true))?;
        rules::new_name(name)?;
        rules::right_kind(parts, true)?;
        let dir = self.folder(parents)?;
        rustix::fs::mkdirat(&dir, name.as_str(), Mode::from_bits_truncate(0o777)).map_err(|e| {
            match e {
                Errno::EXIST => "a file or folder already has this name".to_owned(),
                e => said(e),
            }
        })
    }

    /// Whether the folder at `parts` is there.
    pub fn has_folder(&self, parts: &[String]) -> bool {
        self.folder(parts).is_ok()
    }

    /// Whether `parts` is a folder (else a file), and that it may be renamed or deleted.
    pub fn removable(&self, parts: &[String]) -> Result<bool, String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        let dir = self.folder(parents)?;
        let folder = match rustix::fs::statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
            Err(e) => return Err(unopened(e)),
        };
        // Opened as well: that applies every rule there is about it.
        let access = if folder {
            let opened = self.folder(parts)?;
            self.folder_access(parts, &rustix::fs::fstat(&opened).map_err(said)?)
        } else {
            self.file_in(&dir, parts, name)?.access
        };
        match access {
            Access::Full => Ok(folder),
            Access::Hidden => Err(NOT_THERE.to_owned()),
            Access::Locked => Err(LOCKED.to_owned()),
            Access::View => Err("this can only be viewed here".to_owned()),
            Access::Edit => Err(
                "Irori needs this under its own name, so it can't be renamed or deleted here"
                    .to_owned(),
            ),
        }
    }

    /// Deletes a file, unless it is no longer what `before` read.
    pub fn delete_file(&self, parts: &[String], before: &Opened) -> Result<(), String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        let dir = self.folder(parents)?;
        if self.file_in(&dir, parts, name)?.mark() != before.mark() {
            return Err(
                "another program changed this file at the same time, so it was not deleted; try \
                 again"
                    .to_owned(),
            );
        }
        rustix::fs::unlinkat(&dir, name.as_str(), AtFlags::empty()).map_err(said)
    }

    /// Deletes a folder that is empty. The disk itself refuses any other.
    pub fn delete_folder(&self, parts: &[String]) -> Result<(), String> {
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        let dir = self.folder(parents)?;
        rustix::fs::unlinkat(&dir, name.as_str(), AtFlags::REMOVEDIR).map_err(|e| match e {
            Errno::NOTEMPTY | Errno::EXIST => {
                "only an empty folder can be deleted; this one still has files, which may be \
                 hidden ones"
                    .to_owned()
            }
            e => said(e),
        })
    }

    /// Gives the file or folder at `parts` another name in the same folder.
    pub fn rename(&self, parts: &[String], to: &str) -> Result<Vec<String>, String> {
        let folder = self.removable(parts)?;
        let (name, parents) = parts.split_last().ok_or(NOT_THERE)?;
        let mut target = parents.to_vec();
        target.push(to.to_owned());
        // The new name goes through the same doors as a path from the page.
        if rules::parts(to)?.len() != 1 {
            return Err("a name can't contain /".to_owned());
        }
        rules::new_name(to)?;
        match rules::access(&target, folder) {
            Access::Full => {}
            // A flow file Automations can't read may only need the right name.
            Access::Edit if !folder && rules::is_flow(parts) && rules::is_flow(&target) => {}
            Access::Locked => {
                return Err(
                    "this name is for a file with passwords or keys, which can't be opened here"
                        .to_owned(),
                );
            }
            _ => return Err("Irori uses this name itself; choose another one".to_owned()),
        }
        rules::right_kind(&target, folder)?;
        if folder {
            self.nothing_locked_in(parts, &mut 0)?;
        }
        let dir = self.folder(parents)?;
        // A change of capitals only is the same file to some disks, which then say the name is
        // taken.
        if rules::fold(name) == rules::fold(to) && name != to {
            let (from, there) = (
                rustix::fs::statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(said)?,
                rustix::fs::statat(&dir, to, AtFlags::SYMLINK_NOFOLLOW).ok(),
            );
            if there.is_some_and(|there| identity(&there) == identity(&from)) {
                rustix::fs::renameat(&dir, name.as_str(), &dir, to).map_err(said)?;
                return Ok(target);
            }
        }
        rename_new(&dir, name, to)?;
        Ok(target)
    }

    /// Refuses a folder that has something locked in it, at any depth: under another path its
    /// rules could be others.
    fn nothing_locked_in(&self, parts: &[String], seen: &mut usize) -> Result<(), String> {
        let listing = self.list(parts)?;
        *seen += listing.entries.len();
        if listing.more || *seen > MOST_SEARCHED {
            return Err("this folder has too many files to rename it here".to_owned());
        }
        for entry in listing.entries {
            if entry.access <= Access::Locked {
                return Err(
                    "this folder has a file with passwords or keys in it, so it can't be renamed \
                     here"
                        .to_owned(),
                );
            }
            if entry.folder {
                let mut inside = parts.to_vec();
                inside.push(entry.name);
                self.nothing_locked_in(&inside, seen)?;
            }
        }
        Ok(())
    }
}

/// The folders that opening `data` goes through, those on the way of each link in it included: a
/// link can lead to another link.
fn above(data: &Path) -> Vec<Identity> {
    /// As many links as a system follows in one path.
    const MOST_LINKS: usize = 40;
    let parts = |path: &Path| -> Vec<std::ffi::OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let Ok(data) = std::path::absolute(data) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    let mut links = 0;
    // Where the walk is, never through a link, and what is left of it, the next part last.
    let mut at = PathBuf::new();
    let mut left = parts(&data);
    while let Some(part) = left.pop() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        if let Ok(target) = std::fs::read_link(&next) {
            links += 1;
            if links > MOST_LINKS {
                break;
            }
            // One that starts at the root does so here as well: `join` then drops what is before.
            left.extend(parts(&target));
            continue;
        }
        let Ok(stat) = rustix::fs::stat(&next) else {
            break;
        };
        folders.push(identity(&stat));
        at = next;
    }
    folders
}

/// Whether Automations can read a flow file: its name is the ID of the flow in it.
fn is_readable_flow(name: &str, bytes: &[u8]) -> bool {
    serde_json::from_slice::<irori_flow_types::Flow>(bytes)
        .is_ok_and(|flow| name.strip_suffix(".json") == Some(flow.id.as_str()))
}

/// Whether a file or folder with this access may be written.
fn writable(access: Access) -> Result<(), String> {
    match access {
        Access::Full | Access::Edit => Ok(()),
        Access::View => Err("this can only be viewed here".to_owned()),
        Access::Locked => Err(LOCKED.to_owned()),
        Access::Hidden => Err("this name is reserved for hidden files".to_owned()),
    }
}

/// Renames within a folder, never over something that is there.
fn rename_new(dir: &OwnedFd, from: &str, to: &str) -> Result<(), String> {
    const TAKEN: &str = "a file or folder already has this name";
    match rustix::fs::renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::EXIST) => Err(TAKEN.to_owned()),
        // A disk that can't promise it, such as some network shares: look first instead.
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            match rustix::fs::statat(dir, to, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => rustix::fs::renameat(dir, from, dir, to).map_err(said),
                Ok(_) => Err(TAKEN.to_owned()),
                Err(e) => Err(said(e)),
            }
        }
        Err(e) => Err(said(e)),
    }
}

/// The names in a folder. One that isn't text is left out: the page could not ask for it.
fn names(dir: &OwnedFd) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir).map_err(said)? {
        let entry = entry.map_err(said)?;
        if let Ok(name) = entry.file_name().to_str()
            && name != "."
            && name != ".."
            && OsStr::new(name).len() <= 255
        {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// A field of `stat` as one type: their widths differ between Linux and macOS, and between
/// processors.
fn wide<T: TryInto<N>, N: Default>(field: T) -> N {
    field.try_into().unwrap_or_default()
}

fn identity(stat: &rustix::fs::Stat) -> Identity {
    (wide(stat.st_dev), wide(stat.st_ino))
}

fn size(stat: &rustix::fs::Stat) -> u64 {
    wide(stat.st_size)
}

fn modified(stat: &rustix::fs::Stat) -> i64 {
    wide(stat.st_mtime)
}

pub fn too_large() -> String {
    format!(
        "files larger than {} MB can't be handled here",
        LARGEST / 1024 / 1024
    )
}

/// Why something could not be opened. A link and a missing file read the same.
fn unopened(error: Errno) -> String {
    match error {
        Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::MLINK => NOT_THERE.to_owned(),
        error => said(error),
    }
}

fn said(error: impl Into<std::io::Error>) -> String {
    let error = error.into();
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            "Irori's user is not allowed to do this on this machine".to_owned()
        }
        std::io::ErrorKind::StorageFull => "the disk is full".to_owned(),
        std::io::ErrorKind::ReadOnlyFilesystem => "this disk is read-only".to_owned(),
        _ => format!("the disk said: {error}"),
    }
}
