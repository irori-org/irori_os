//! What an isolated extension sees of the file system: a new, empty root with only what it needs
//! put in it.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rustix::fs::StatVfsMountFlags;
use rustix::mount::{
    MountFlags, MountPropagationFlags, UnmountFlags, mount, mount_bind_recursive, mount_change,
    mount_remount, unmount,
};
use rustix::process::pivot_root;

use crate::Spec;

/// The programs and libraries of the system. A link (`/lib` is one to `/usr/lib` on most) is made
/// again, and what isn't there is left out.
const SYSTEM: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64"];

/// What programs read in `/etc` to load libraries, check certificates, and tell names and the time.
const ETC: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
    "/etc/ca-certificates.conf",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/passwd",
    "/etc/group",
    "/etc/localtime",
    "/etc/timezone",
];

const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// Where `/etc/resolv.conf` and `/etc/hosts` lead.
const NAMES: &str = "/run/irori/names";

/// While the new root is being made: this process's root is an empty folder that holds the old root
/// and the new one.
const OLD: &str = "/old";
const NEW: &str = "/new";

/// Replaces this process's root with one that holds only what `spec` says.
pub fn build(spec: &Spec) -> Result<(), String> {
    // Nothing done here is to reach the mounts of the system.
    mount_change(
        "/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    )
    .map_err(|e| format!("separating its mounts: {e}"))?;
    empty("/tmp")?;
    make_dir("/tmp/old")?;
    make_dir("/tmp/new")?;
    pivot_root("/tmp", "/tmp/old").map_err(|e| format!("changing its root: {e}"))?;
    std::env::set_current_dir("/").map_err(|e| format!("changing its root: {e}"))?;
    // A mount of its own, to be the next root.
    empty(NEW)?;

    let mut read_only: Vec<PathBuf> = Vec::new();
    for path in SYSTEM.iter().chain(ETC).map(Path::new) {
        if let Some(bound) = bind_or_link(path)? {
            read_only.push(bound);
        }
    }

    for dir in ["/tmp", "/run", "/dev", "/dev/shm"] {
        make_dir(inside(NEW, dir))?;
        if dir != "/dev/shm" {
            empty(inside(NEW, dir))?;
        }
    }
    for device in DEVICES.iter().map(Path::new) {
        bind(device, device)?;
    }
    for (link, to) in [
        ("/dev/fd", "/proc/self/fd"),
        ("/dev/stdin", "/proc/self/fd/0"),
        ("/dev/stdout", "/proc/self/fd/1"),
        ("/dev/stderr", "/proc/self/fd/2"),
    ] {
        make_link(to.as_ref(), &inside(NEW, link))?;
    }
    make_dir(inside(NEW, "/proc"))?;
    mount(
        "proc",
        inside(NEW, "/proc"),
        "proc",
        MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
        None,
    )
    .map_err(|e| format!("this system refuses it a list of processes of its own: {e}"))?;

    if let Some(names) = &spec.names {
        bind(names, Path::new(NAMES))?;
        read_only.push(inside(NEW, NAMES));
        for file in ["resolv.conf", "hosts"] {
            let link = inside(NEW, Path::new("/etc").join(file));
            make_link(&Path::new(NAMES).join(file), &link)?;
        }
    }

    // A folder before what is inside it, whichever list each is in.
    let mut given: Vec<(&PathBuf, bool)> = (spec.read_only.iter().map(|path| (path, true)))
        .chain(spec.read_write.iter().map(|path| (path, false)))
        .collect();
    given.sort();
    for (path, only_read) in given {
        bind(path, path)?;
        if only_read {
            read_only.push(inside(NEW, path));
        }
    }
    for node in &spec.nodes {
        if inside(OLD, node).exists() {
            bind(node, node)?;
        }
    }

    // After every mount is in place, because each one below a folder has to be made read-only by
    // itself. What it may write is left alone, even when it is inside something it may only read.
    let writable: Vec<PathBuf> = (spec.read_write.iter().chain(&spec.nodes))
        .map(|path| inside(NEW, path))
        .collect();
    for mounted in mounts()? {
        let last = |list: &[PathBuf]| {
            (list.iter().filter(|path| mounted.starts_with(path)))
                .map(|path| path.as_os_str().len())
                .max()
        };
        if last(&read_only) > last(&writable) {
            make_read_only(&mounted)?;
        }
    }
    make_read_only(Path::new(NEW))?;

    unmount(OLD, UnmountFlags::DETACH).map_err(|e| format!("leaving the old root: {e}"))?;
    // The new root takes the place of the folder that held it, which is then let go.
    std::env::set_current_dir(NEW).map_err(|e| format!("entering its root: {e}"))?;
    pivot_root(".", ".").map_err(|e| format!("entering its root: {e}"))?;
    unmount(".", UnmountFlags::DETACH).map_err(|e| format!("entering its root: {e}"))?;
    std::env::set_current_dir("/").map_err(|e| format!("entering its root: {e}"))
}

/// Where the absolute `path` is under `root`.
fn inside(root: &str, path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    Path::new(root).join(path.strip_prefix("/").unwrap_or(path))
}

/// Mounts an empty folder that is kept in memory.
fn empty(at: impl AsRef<Path>) -> Result<(), String> {
    let at = at.as_ref();
    mount(
        "tmpfs",
        at,
        "tmpfs",
        MountFlags::NOSUID | MountFlags::NODEV,
        Some(c"mode=0755"),
    )
    .map_err(|e| format!("this system refuses mounts ({}): {e}", at.display()))
}

fn make_dir(at: impl AsRef<Path>) -> Result<(), String> {
    let at = at.as_ref();
    fs::create_dir_all(at).map_err(|e| format!("making {}: {e}", at.display()))
}

fn make_link(to: &Path, link: &Path) -> Result<(), String> {
    if let Some(parent) = link.parent() {
        make_dir(parent)?;
    }
    std::os::unix::fs::symlink(to, link).map_err(|e| format!("making {}: {e}", link.display()))
}

/// Puts `path` of the system in the new root, and answers with where, if it's there and isn't a
/// link within the system.
fn bind_or_link(path: &Path) -> Result<Option<PathBuf>, String> {
    let from = inside(OLD, path);
    let Ok(about) = fs::symlink_metadata(&from) else {
        return Ok(None);
    };
    if about.is_symlink() {
        let to = fs::read_link(&from).map_err(|e| format!("reading {}: {e}", path.display()))?;
        make_link(&to, &inside(NEW, path))?;
        return Ok(None);
    }
    bind(path, path)?;
    Ok(Some(inside(NEW, path)))
}

/// Shows `path` of the old root at `at` in the new one, with what is mounted below it.
fn bind(path: &Path, at: &Path) -> Result<(), String> {
    let why = |e: &dyn std::fmt::Display| format!("giving it {}: {e}", path.display());
    let (from, to) = (inside(OLD, path), inside(NEW, at));
    if fs::metadata(&from).map_err(|e| why(&e))?.is_dir() {
        make_dir(&to)?;
    } else {
        if let Some(parent) = to.parent() {
            make_dir(parent)?;
        }
        if !to.exists() {
            fs::File::create(&to).map_err(|e| why(&e))?;
        }
    }
    mount_bind_recursive(&from, &to).map_err(|e| why(&e))
}

/// Makes one mount read-only. The kernel refuses to loosen what the mount had when it came into the
/// namespace, so that is said again.
fn make_read_only(at: &Path) -> Result<(), String> {
    let why = |e: rustix::io::Errno| format!("making {} read-only: {e}", at.display());
    let had = rustix::fs::statvfs(at).map_err(why)?.f_flag;
    let mut flags = MountFlags::BIND | MountFlags::RDONLY;
    for (one, same) in [
        (StatVfsMountFlags::NOSUID, MountFlags::NOSUID),
        (StatVfsMountFlags::NODEV, MountFlags::NODEV),
        (StatVfsMountFlags::NOEXEC, MountFlags::NOEXEC),
        (StatVfsMountFlags::NOATIME, MountFlags::NOATIME),
        (StatVfsMountFlags::NODIRATIME, MountFlags::NODIRATIME),
        // `ST_RELATIME`, which rustix has no name for.
        (
            StatVfsMountFlags::from_bits_retain(0x1000),
            MountFlags::RELATIME,
        ),
    ] {
        if had.contains(one) {
            flags |= same;
        }
    }
    mount_remount(at, flags, c"").map_err(why)
}

/// Every mount under the new root, as this process sees it.
fn mounts() -> Result<Vec<PathBuf>, String> {
    // The old root's `/proc` still knows this process by the number it has there.
    let table = inside(OLD, "/proc/self/mountinfo");
    let table = fs::read(&table).map_err(|e| format!("reading its mounts: {e}"))?;
    Ok(table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.split(|byte| *byte == b' ').nth(4))
        .map(unescape)
        .filter(|path| path.starts_with(NEW) && path != Path::new(NEW))
        .collect())
}

/// A path as `mountinfo` writes it: a space is `\040`.
fn unescape(written: &[u8]) -> PathBuf {
    let mut path = Vec::with_capacity(written.len());
    let mut rest = written;
    while let Some((byte, after)) = rest.split_first() {
        let octal = (*byte == b'\\')
            .then(|| after.get(..3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        if let Some(real) = octal {
            path.push(real);
            rest = &after[3..];
        } else {
            path.push(*byte);
            rest = after;
        }
    }
    PathBuf::from(OsString::from_vec(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_read_back_as_it_was() {
        assert_eq!(unescape(br"/new/a\040b\134c"), Path::new(r"/new/a b\c"));
        assert_eq!(unescape(br"/new/\04"), Path::new(r"/new/\04"));
    }

    #[test]
    fn a_path_is_placed_under_a_root() {
        assert_eq!(inside(NEW, "/usr/lib"), Path::new("/new/usr/lib"));
        assert_eq!(inside(OLD, "/"), Path::new("/old/"));
    }
}
