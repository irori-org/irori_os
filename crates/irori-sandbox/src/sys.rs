//! The calls to the kernel, and the only `unsafe` code in Irori. Each function is one step of
//! `launcher.rs`.

#![allow(
    unsafe_code,
    reason = "these calls have no safe interface; each block says why it is sound"
)]

use std::io;

use rustix::thread::{
    CapabilitySet, CapabilitySets, UnshareFlags, clear_ambient_capability_set,
    configure_capability_in_ambient_set, remove_capability_from_bounding_set, set_capabilities,
    set_no_new_privs,
};

/// What the inside role still has to do: mount, turn on loopback, and give this up again.
const SETUP: [CapabilitySet; 3] = [
    CapabilitySet::SYS_ADMIN,
    CapabilitySet::NET_ADMIN,
    CapabilitySet::SETPCAP,
];

/// Closes every open file but stdin, stdout and stderr.
pub fn close_inherited() -> io::Result<()> {
    let open: Vec<i32> = std::fs::read_dir("/proc/self/fd")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in open {
        // SAFETY: this runs first, in a process with one thread that has opened nothing of its own,
        // so no Rust value owns one of these. The folder's own is closed already: EBADF, ignored.
        unsafe { libc::close(fd) };
    }
    Ok(())
}

/// Moves this process to a user, mount and IPC namespace of its own, and what it starts next to a
/// process namespace; and to an empty network with `own_network`. Keeps its user and group.
pub fn enter_namespaces(own_network: bool) -> Result<(), String> {
    let (uid, gid) = (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    );
    let mut flags =
        UnshareFlags::NEWUSER | UnshareFlags::NEWNS | UnshareFlags::NEWPID | UnshareFlags::NEWIPC;
    if own_network {
        flags |= UnshareFlags::NEWNET;
    }
    // SAFETY: unsound only for a file table shared with another thread (`FILES`), which these
    // flags don't touch, and there is no other thread.
    unsafe { rustix::thread::unshare_unsafe(flags) }
        .map_err(|e| format!("this system refuses new namespaces: {e}"))?;
    // The kernel can take the right to write the maps away with the change of namespace.
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::Dumpable)
        .map_err(|e| e.to_string())?;
    let write = |file: &str, text: String| {
        std::fs::write(format!("/proc/self/{file}"), text)
            .map_err(|e| format!("this system refuses the user namespace ({file}): {e}"))
    };
    write("setgroups", "deny".to_owned())?;
    write("uid_map", format!("{uid} {uid} 1"))?;
    write("gid_map", format!("{gid} {gid} 1"))?;
    // A program started by a user that isn't root loses every capability unless it is "ambient".
    let all = SETUP
        .iter()
        .fold(CapabilitySet::empty(), |all, one| all | *one);
    let sets = CapabilitySets {
        effective: all,
        permitted: all,
        inheritable: all,
    };
    set_capabilities(None, sets).map_err(|e| format!("this system refuses capabilities: {e}"))?;
    for one in SETUP {
        configure_capability_in_ambient_set(one, true)
            .map_err(|e| format!("this system refuses capabilities: {e}"))?;
    }
    Ok(())
}

/// Gives up every capability, for this process and whatever it starts, for good.
pub fn drop_rights() -> io::Result<()> {
    set_no_new_privs(true)?;
    for bit in 0..64 {
        // The kernel knows fewer than 64, and says so of the rest.
        let _ = remove_capability_from_bounding_set(CapabilitySet::from_bits_retain(1 << bit));
    }
    clear_ambient_capability_set()?;
    let none = CapabilitySet::empty();
    set_capabilities(
        None,
        CapabilitySets {
            effective: none,
            permitted: none,
            inheritable: none,
        },
    )?;
    Ok(())
}

/// Turns on `lo` in a network namespace of this process's own, which gives it 127.0.0.1.
pub fn loopback_up() -> io::Result<()> {
    // SAFETY: plain calls on a socket opened and closed here. `request` is a zeroed `ifreq`, which
    // is valid, with a name that ends in zero, and outlives the call that reads it.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut request: libc::ifreq = std::mem::zeroed();
        for (to, from) in request.ifr_name.iter_mut().zip(b"lo") {
            *to = *from as libc::c_char;
        }
        request.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let done = libc::ioctl(socket, libc::SIOCSIFFLAGS as _, &raw const request);
        let result = if done < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        libc::close(socket);
        result
    }
}

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7;

/// Refuses `socket(AF_UNIX)` from here on, to this process and what it starts, and the ways around
/// that: `io_uring`, which opens sockets without the call, and the calls of another architecture
/// (32-bit ones, and x32 on Intel/AMD), which have other numbers. `socketpair` still works.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub fn refuse_unix_sockets() -> io::Result<()> {
    // Classic BPF over `struct seccomp_data`: `nr` at 0, `arch` at 4, the first argument at 16
    // (its low half: both architectures are little-endian, and a domain is an `int`).
    const LOAD: u16 = 0x20;
    const IF_EQUAL: u16 = 0x15;
    const IF_AT_LEAST: u16 = 0x35;
    const RETURN: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const REFUSE: u32 = 0x0005_0000;
    const X32: u32 = 0x4000_0000;
    let no_such_call = REFUSE | libc::ENOSYS as u32;
    let step = |code, k| libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    };
    // Goes on with the next step when true, and skips it when not.
    let when = |code, k| libc::sock_filter {
        code,
        jt: 0,
        jf: 1,
        k,
    };
    // Skips the next step when true, and goes on with it when not.
    let unless = |code, k| libc::sock_filter {
        code,
        jt: 1,
        jf: 0,
        k,
    };
    let mut filter = [
        step(LOAD, 4),
        unless(IF_EQUAL, ARCH),
        step(RETURN, no_such_call),
        step(LOAD, 0),
        when(IF_AT_LEAST, X32),
        step(RETURN, no_such_call),
        when(IF_EQUAL, libc::SYS_io_uring_setup as u32),
        step(RETURN, no_such_call),
        unless(IF_EQUAL, libc::SYS_socket as u32),
        step(RETURN, ALLOW),
        step(LOAD, 16),
        when(IF_EQUAL, libc::AF_UNIX as u32),
        step(RETURN, REFUSE | libc::EACCES as u32),
        step(RETURN, ALLOW),
    ];
    let program = libc::sock_fprog {
        len: filter.len() as libc::c_ushort,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: `program` points at `filter`, both live across the call, and the kernel copies them.
    let done = unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &raw const program,
        )
    };
    if done < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// There is no filter for this architecture, and an extension that needs one isn't started.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub fn refuse_unix_sockets() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
