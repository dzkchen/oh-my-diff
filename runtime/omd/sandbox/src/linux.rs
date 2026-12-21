use crate::Network;
use crate::Policy;
use crate::landlock;
use crate::landlock::Carve;
use crate::seccomp;
use crate::seccomp::Rule;
use crate::seccomp::Test;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

pub use crate::landlock::Rule as PathRule;

const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/ptmx",
];

const TERMINAL_IOCTLS: &[u32] = &[
    0x5401,
    0x5402,
    0x5403,
    0x5404,
    0x5405,
    0x5406,
    0x5407,
    0x5408,
    0x5409,
    0x540a,
    0x540b,
    0x540e,
    0x540f,
    0x5410,
    0x5411,
    0x5413,
    0x5414,
    0x5415,
    0x541b,
    0x5421,
    0x5422,
    0x5429,
    0x5441,
    0x5450,
    0x5451,
    0x5452,
    0x5460,
    0x802c_542a,
    0x402c_542b,
    0x402c_542c,
    0x402c_542d,
    0x8004_5430,
    0x4004_5431,
    0x8008_6601,
    0x4004_9409,
    0x4020_940d,
    0xc018_9436,
    0xc020_660b,
];
const TIOCSTI: u32 = 0x5412;
const TIOCLINUX: u32 = 0x541c;

pub use crate::supervisor::exec;
pub use crate::supervisor::grants_available;
pub use crate::supervisor::supervise;

pub fn needs_supervisor(policy: &Policy) -> bool {
    effective_abi(policy).is_ok_and(|abi| supervised(abi, policy, false))
}

pub fn isolation_available(policy: &Policy) -> bool {
    policy.confine_files && pids_work()
}

pub fn probe() -> Result<u32, String> {
    static PROBE: OnceLock<Result<u32, String>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let abi = landlock::abi()?;
            if unsafe { libc::prctl(libc::PR_GET_SECCOMP) } < 0 {
                return Err("sandbox_unavailable: this kernel has no seccomp filtering".into());
            }
            if !seccomp::user_notification_available() {
                return Err("sandbox_unavailable: seccomp user notification is missing (Linux 5.0 or later; blocked by some container runtimes)".into());
            }
            Ok(abi)
        })
        .clone()
}

pub fn effective_abi(policy: &Policy) -> Result<u32, String> {
    let kernel = probe()?;
    Ok(policy.abi.map_or(kernel, |forced| forced.clamp(1, kernel)))
}

pub fn path_rules(policy: &Policy, private_terminals: bool) -> Vec<PathRule> {
    let mut roots: Vec<(PathBuf, u64)> = Vec::new();
    if policy.full_read {
        roots.push(("/".into(), landlock::READ));
    }
    roots.extend(
        policy
            .read
            .iter()
            .map(|path| (path.clone(), landlock::READ)),
    );
    roots.extend(
        policy
            .write
            .iter()
            .map(|path| (path.clone(), landlock::WRITE)),
    );
    let carve = Carve::new(&policy.protected, &policy.read_only);
    let mut rules = landlock::compile(&roots, &carve);
    rules.extend(
        DEVICES
            .iter()
            .chain(private_terminals.then_some(&"/dev/pts"))
            .map(PathBuf::from)
            .filter(|path| path.exists())
            .map(|path| PathRule {
                access: if path.is_dir() {
                    landlock::DEVICE | landlock::READ_DIR
                } else {
                    landlock::DEVICE
                },
                path,
            }),
    );
    rules
}

pub(crate) const RET_USER_NOTIF: u32 = 0x7fc0_0000;

/// Whether the policy needs the user-notification supervisor: socket grants, or signal scoping the kernel's Landlock lacks.
pub fn supervised(abi: u32, policy: &Policy, isolated: bool) -> bool {
    policy.confine_files
        && (abi < 6 && !isolated
            || policy.network == Network::None
                && (policy.loopback || !policy.unix_sockets.is_empty()))
}

const SIGNALS: &[i64] = &[
    libc::SYS_kill,
    libc::SYS_tkill,
    libc::SYS_tgkill,
    libc::SYS_rt_sigqueueinfo,
    libc::SYS_rt_tgsigqueueinfo,
    libc::SYS_pidfd_send_signal,
];

#[cfg(target_arch = "x86_64")]
const SYS_KEXEC_FILE_LOAD: libc::c_long = 320;
#[cfg(target_arch = "aarch64")]
const SYS_KEXEC_FILE_LOAD: libc::c_long = 294;
const ST_RELATIME: libc::c_ulong = 0x1000;
const CLONE_NEWUSER: u32 = libc::CLONE_NEWUSER as u32;

pub(crate) fn filter_rules(abi: u32, policy: &Policy, isolated: bool) -> Vec<Rule> {
    let network = policy.network;
    let supervised = supervised(abi, policy, isolated);
    let deny = seccomp::errno(libc::EPERM);
    let mut rules: Vec<Rule> = [
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_getfd,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_move_mount,
        libc::SYS_open_tree,
        libc::SYS_mount_setattr,
        libc::SYS_kexec_load,
        SYS_KEXEC_FILE_LOAD,
    ]
    .into_iter()
    .map(|nr| Rule::always(nr, deny))
    .collect();
    rules.push(Rule {
        nr: libc::SYS_ioctl,
        tests: vec![Test::Eq(1, TIOCSTI)],
        action: deny,
    });
    rules.push(Rule {
        nr: libc::SYS_ioctl,
        tests: vec![Test::Eq(1, TIOCLINUX)],
        action: deny,
    });
    rules.extend([
        Rule {
            nr: libc::SYS_unshare,
            tests: vec![Test::MaskedEq(0, CLONE_NEWUSER, CLONE_NEWUSER)],
            action: deny,
        },
        Rule {
            nr: libc::SYS_clone,
            tests: vec![Test::MaskedEq(0, CLONE_NEWUSER, CLONE_NEWUSER)],
            action: deny,
        },
        Rule::always(libc::SYS_setns, deny),
        Rule::always(libc::SYS_clone3, seccomp::errno(libc::ENOSYS)),
    ]);
    if policy.confine_files && abi < 3 {
        rules.push(Rule::always(libc::SYS_truncate, deny));
    }
    if policy.confine_files && abi < 5 {
        rules.push(Rule {
            nr: libc::SYS_ioctl,
            tests: TERMINAL_IOCTLS
                .iter()
                .map(|request| Test::Ne(1, *request))
                .collect(),
            action: seccomp::errno(libc::ENOTTY),
        });
    }
    match network {
        Network::All => {}
        Network::Unix => rules.push(Rule {
            nr: libc::SYS_socket,
            tests: vec![Test::Ne(0, libc::AF_UNIX as u32)],
            action: deny,
        }),
        Network::None => {
            let mut domains = vec![Test::Ne(0, libc::AF_UNIX as u32)];
            if policy.loopback {
                domains.push(Test::Ne(0, libc::AF_INET as u32));
                domains.push(Test::Ne(0, libc::AF_INET6 as u32));
                for domain in [libc::AF_INET, libc::AF_INET6] {
                    rules.push(Rule {
                        nr: libc::SYS_socket,
                        tests: vec![
                            Test::Eq(0, domain as u32),
                            Test::MaskedNe(1, 0xf, libc::SOCK_STREAM as u32),
                        ],
                        action: deny,
                    });
                    rules.push(Rule {
                        nr: libc::SYS_socket,
                        tests: vec![
                            Test::Eq(0, domain as u32),
                            Test::Ne(2, 0),
                            Test::Ne(2, libc::IPPROTO_TCP as u32),
                        ],
                        action: deny,
                    });
                }
                rules.push(Rule::always(
                    libc::SYS_listen,
                    if supervised { RET_USER_NOTIF } else { deny },
                ));
            }
            rules.push(Rule {
                nr: libc::SYS_socket,
                tests: domains,
                action: deny,
            });
            rules.push(Rule {
                nr: libc::SYS_socket,
                tests: vec![
                    Test::Eq(0, libc::AF_UNIX as u32),
                    Test::MaskedNe(1, 0xf, libc::SOCK_STREAM as u32),
                    Test::MaskedNe(1, 0xf, libc::SOCK_SEQPACKET as u32),
                ],
                action: deny,
            });
            rules.push(Rule {
                nr: libc::SYS_socketpair,
                tests: vec![
                    Test::MaskedNe(1, 0xf, libc::SOCK_STREAM as u32),
                    Test::MaskedNe(1, 0xf, libc::SOCK_SEQPACKET as u32),
                ],
                action: deny,
            });
            for (nr, flags) in [
                (libc::SYS_sendto, 3),
                (libc::SYS_sendmsg, 2),
                (libc::SYS_sendmmsg, 3),
            ] {
                rules.push(Rule {
                    nr,
                    tests: vec![Test::MaskedNe(flags, libc::MSG_FASTOPEN as u32, 0)],
                    action: deny,
                });
            }
            let granted = policy.loopback || !policy.unix_sockets.is_empty();
            rules.push(Rule::always(
                libc::SYS_connect,
                if supervised && granted {
                    RET_USER_NOTIF
                } else {
                    deny
                },
            ));
            rules.push(Rule::always(
                libc::SYS_bind,
                if supervised && policy.loopback {
                    RET_USER_NOTIF
                } else {
                    deny
                },
            ));
        }
    }
    if supervised && abi < 6 && !isolated {
        rules.extend(SIGNALS.iter().map(|nr| Rule::always(*nr, RET_USER_NOTIF)));
        rules.extend(signal_owners(None));
    }
    rules
}

const F_SETOWN_EX: u32 = 15;
const FIOSETOWN: u32 = 0x8901;
const SIOCSPGRP: u32 = 0x8902;

/// Denies naming another process as the owner of a file's SIGIO, which Landlock scopes only from ABI 6.
fn signal_owners(allowed: Option<u32>) -> Vec<Rule> {
    let deny = seccomp::errno(libc::EPERM);
    let mut owner = vec![Test::Eq(1, libc::F_SETOWN as u32), Test::Ne(2, 0)];
    owner.extend(allowed.map(|pid| Test::Ne(2, pid)));
    vec![
        Rule {
            nr: libc::SYS_fcntl,
            tests: owner,
            action: deny,
        },
        Rule {
            nr: libc::SYS_fcntl,
            tests: vec![Test::Eq(1, F_SETOWN_EX)],
            action: deny,
        },
        Rule {
            nr: libc::SYS_ioctl,
            tests: vec![Test::Eq(1, FIOSETOWN)],
            action: deny,
        },
        Rule {
            nr: libc::SYS_ioctl,
            tests: vec![Test::Eq(1, SIOCSPGRP)],
            action: deny,
        },
    ]
}

fn path_bytes(path: &std::path::Path) -> Option<std::ffi::CString> {
    std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())).ok()
}

fn mount(
    source: Option<&std::ffi::CStr>,
    target: &std::ffi::CStr,
    kind: Option<&std::ffi::CStr>,
    flags: libc::c_ulong,
    data: Option<&std::ffi::CStr>,
) -> bool {
    let pointer =
        |value: Option<&std::ffi::CStr>| value.map_or(std::ptr::null(), std::ffi::CStr::as_ptr);
    unsafe {
        libc::mount(
            pointer(source),
            target.as_ptr(),
            pointer(kind),
            flags,
            pointer(data).cast(),
        ) == 0
    }
}

fn read_only_bind(path: &std::path::Path) -> bool {
    let Some(target) = path_bytes(path) else {
        return false;
    };
    if !mount(
        Some(&target),
        &target,
        None,
        libc::MS_BIND | libc::MS_REC,
        None,
    ) {
        return false;
    }
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    if unsafe { libc::statvfs(target.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return false;
    }
    let flags = unsafe { stat.assume_init() }.f_flag;
    let locked = [
        (libc::ST_NOSUID, libc::MS_NOSUID),
        (libc::ST_NODEV, libc::MS_NODEV),
        (libc::ST_NOEXEC, libc::MS_NOEXEC),
        (libc::ST_NOATIME, libc::MS_NOATIME),
        (libc::ST_NODIRATIME, libc::MS_NODIRATIME),
        (ST_RELATIME, libc::MS_RELATIME),
    ]
    .into_iter()
    .filter(|(stat, _)| flags & stat != 0)
    .fold(0, |all, (_, mount)| all | mount);
    mount(
        None,
        &target,
        None,
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | locked,
        None,
    )
}

fn hide(path: &std::path::Path) -> bool {
    let Some(target) = path_bytes(path) else {
        return false;
    };
    if path.is_dir() {
        return mount(
            Some(c"none"),
            &target,
            Some(c"tmpfs"),
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            Some(c"size=0,mode=000"),
        );
    }
    read_only_bind_from(c"/dev/null", &target)
}

fn read_only_bind_from(source: &std::ffi::CStr, target: &std::ffi::CStr) -> bool {
    mount(Some(source), target, None, libc::MS_BIND, None)
        && mount(
            None,
            target,
            None,
            libc::MS_BIND
                | libc::MS_REMOUNT
                | libc::MS_RDONLY
                | libc::MS_NOSUID
                | libc::MS_NODEV
                | libc::MS_NOEXEC,
            None,
        )
}

fn inside(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

/// Whether the path passes through a symbolic link that a write root lets the program replace.
fn linked(path: &Path, writes: &[PathBuf]) -> bool {
    path.ancestors().any(|ancestor| {
        std::fs::symlink_metadata(ancestor).is_ok_and(|found| found.file_type().is_symlink())
            && ancestor
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .is_some_and(|parent| inside(&parent, writes))
    })
}

fn canonical_roots(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect()
}

/// Whether unprivileged user and mount namespaces work here, tried in a throwaway child so a failure leaves this process untouched.
fn namespaces_work() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| unsafe {
        let child = libc::fork();
        if child == 0 {
            let (uid, gid) = (libc::getuid(), libc::getgid());
            let ok = libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) == 0
                && std::fs::write("/proc/self/setgroups", "deny").is_ok()
                && std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).is_ok()
                && std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).is_ok()
                && mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE, None)
                && mount(Some(c"/"), c"/", None, libc::MS_BIND | libc::MS_REC, None);
            libc::_exit(if ok { 0 } else { 1 });
        }
        let mut status = 0;
        child > 0
            && libc::waitpid(child, &mut status, 0) == child
            && libc::WIFEXITED(status)
            && libc::WEXITSTATUS(status) == 0
    })
}

fn enter_user(extra: libc::c_int) -> bool {
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    (unsafe { libc::unshare(libc::CLONE_NEWUSER | extra) == 0 }) && map(uid, gid)
}

fn map(uid: u32, gid: u32) -> bool {
    std::fs::write("/proc/self/setgroups", "deny").is_ok()
        && std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).is_ok()
        && std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).is_ok()
}

fn private_proc() -> bool {
    (unsafe { libc::unshare(libc::CLONE_NEWNS) == 0 })
        && mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE, None)
        && mount(
            Some(c"proc"),
            c"/proc",
            Some(c"proc"),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            None,
        )
}

/// Whether a pid namespace with its own `/proc` works here, tried in throwaway children.
fn pids_work() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| unsafe {
        if !namespaces_work() {
            return false;
        }
        let child = libc::fork();
        if child == 0 {
            if !enter_user(libc::CLONE_NEWPID) {
                libc::_exit(1);
            }
            let init = libc::fork();
            if init == 0 {
                libc::_exit(if private_proc() { 0 } else { 1 });
            }
            let mut status = 0;
            let ok = init > 0
                && libc::waitpid(init, &mut status, 0) == init
                && libc::WIFEXITED(status)
                && libc::WEXITSTATUS(status) == 0;
            libc::_exit(if ok { 0 } else { 1 });
        }
        let mut status = 0;
        child > 0
            && libc::waitpid(child, &mut status, 0) == child
            && libc::WIFEXITED(status)
            && libc::WEXITSTATUS(status) == 0
    })
}

/// Maps the parent's ids into the user namespace the caller was cloned into.
pub(crate) fn enter_isolation(uid: u32, gid: u32) -> Result<(), String> {
    if map(uid, gid) {
        Ok(())
    } else {
        Err(format!(
            "sandbox_unavailable: pid namespace: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Mounts a `/proc` that shows only the new pid namespace; runs as its first process.
pub(crate) fn mount_private_proc() -> Result<(), String> {
    if private_proc() {
        Ok(())
    } else {
        Err(format!(
            "sandbox_unavailable: private /proc: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Mounts read-only and protected paths inside write roots in a private namespace and returns the missing paths it could not cover.
fn mount_layer(policy: &Policy, in_userns: bool) -> Result<Option<Vec<PathBuf>>, String> {
    if !namespaces_work() {
        return Ok(None);
    }
    let writes = canonical_roots(&policy.write);
    let mut residual = Vec::new();
    let mut place = |path: &PathBuf| -> Option<PathBuf> {
        if let Ok(found) = path.canonicalize() {
            return Some(found);
        }
        if first_missing(path, &writes).is_some() {
            residual.push(path.clone());
        }
        None
    };
    let mut read_only: Vec<PathBuf> = policy.read_only.iter().filter_map(&mut place).collect();
    let mut hidden: Vec<PathBuf> = policy.protected.iter().filter_map(&mut place).collect();
    for paths in [&mut read_only, &mut hidden] {
        paths.retain(|path| inside(path, &writes));
        paths.sort();
        paths.dedup();
    }
    let mut pinned: Vec<PathBuf> = read_only
        .iter()
        .chain(&hidden)
        .flat_map(|path| {
            path.ancestors()
                .skip(1)
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .filter(|ancestor| {
            ancestor
                .parent()
                .is_some_and(|parent| inside(parent, &writes))
        })
        .collect();
    pinned.sort_by_key(|path| path.components().count());
    pinned.dedup();
    let failed = |step: &str| {
        format!(
            "sandbox_unavailable: mount layer: {step}: {}",
            std::io::Error::last_os_error()
        )
    };
    let entered = if in_userns {
        unsafe { libc::unshare(libc::CLONE_NEWNS) == 0 }
    } else {
        enter_user(libc::CLONE_NEWNS)
    };
    if !(entered && mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE, None)) {
        return Err(failed("namespace"));
    }
    for path in &pinned {
        let name = path_bytes(path).ok_or("sandbox_unavailable: mount layer: path")?;
        if !mount(Some(&name), &name, None, libc::MS_BIND | libc::MS_REC, None) {
            return Err(failed(&path.display().to_string()));
        }
    }
    for path in &read_only {
        if !read_only_bind(path) {
            return Err(failed(&path.display().to_string()));
        }
    }
    for path in &hidden {
        if !hide(path) {
            return Err(failed(&path.display().to_string()));
        }
    }
    let terminals = mount(
        Some(c"devpts"),
        c"/dev/pts",
        Some(c"devpts"),
        libc::MS_NOSUID | libc::MS_NOEXEC,
        Some(c"newinstance,ptmxmode=0666,mode=0620"),
    ) && mount(
        Some(c"/dev/pts/ptmx"),
        c"/dev/ptmx",
        None,
        libc::MS_BIND,
        None,
    );
    if !terminals {
        residual.push(PathBuf::from("/dev/pts"));
    }
    Ok(Some(residual))
}

fn first_missing(path: &Path, writes: &[PathBuf]) -> Option<PathBuf> {
    let missing = path
        .ancestors()
        .take_while(|ancestor| std::fs::symlink_metadata(ancestor).is_err())
        .last()?;
    let parent = missing.parent()?.canonicalize().ok()?;
    inside(&parent, writes).then(|| parent.join(missing.file_name().unwrap_or_default()))
}

/// The missing components of a path, outermost first, when the outermost one's parent lies inside a write root.
fn missing_chain(path: &Path, writes: &[PathBuf]) -> Vec<PathBuf> {
    let Some(first) = first_missing(path, writes) else {
        return Vec::new();
    };
    let missing: Vec<&Path> = path
        .ancestors()
        .take_while(|ancestor| std::fs::symlink_metadata(ancestor).is_err())
        .collect();
    let Some(top) = missing.last().copied() else {
        return Vec::new();
    };
    missing
        .iter()
        .rev()
        .filter_map(|ancestor| ancestor.strip_prefix(top).ok())
        .map(|rest| {
            if rest.as_os_str().is_empty() {
                first.clone()
            } else {
                first.join(rest)
            }
        })
        .collect()
}

/// An empty directory or file standing in for a missing read-only or protected path while a sandbox mounts over it.
pub struct Placeholder {
    path: PathBuf,
    lock: Option<std::fs::File>,
}

fn placeholder_locks(directory: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    directory.is_absolute().then_some(())?;
    match std::fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let metadata = std::fs::symlink_metadata(directory).ok()?;
    use std::os::unix::fs::MetadataExt;
    (metadata.is_dir() && metadata.uid() == unsafe { libc::getuid() })
        .then(|| directory.to_path_buf())
}

fn lock_name(path: &Path) -> String {
    let hash = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}.lock")
}

fn lock_file(directory: &Path, path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join(lock_name(path)))
        .ok()
}

fn identity(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some(format!("{} {}", metadata.dev(), metadata.ino()))
}

pub fn prepare(policy: &Policy) -> Result<Vec<Placeholder>, String> {
    if !policy.confine_files || !namespaces_work() {
        return Ok(Vec::new());
    }
    let writes = canonical_roots(&policy.write);
    let everything = writes.iter().any(|root| root == Path::new("/"));
    let mut targets = Vec::new();
    let mut directories = Vec::new();
    let read_only = policy.read_only.iter().map(|path| (path, true));
    let protected = policy
        .protected
        .iter()
        .filter(|_| !everything)
        .map(|path| (path, policy.directories.contains(path)));
    for (path, directory) in read_only.chain(protected) {
        let chain = missing_chain(path, &writes);
        if directory {
            directories.extend(chain.last().cloned());
        }
        targets.extend(chain);
    }
    targets.sort();
    targets.dedup();
    directories.extend(
        targets
            .iter()
            .filter_map(|path| path.parent().map(Path::to_path_buf)),
    );
    let locks = policy.locks.as_deref().and_then(placeholder_locks);
    let mut placeholders = Vec::new();
    for path in targets {
        use std::io::Read;
        use std::io::Seek;
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let lock = locks
            .as_deref()
            .and_then(|directory| lock_file(directory, &path));
        if let Some(lock) = &lock {
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH) };
        }
        let created = if directories.contains(&path) {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map(drop)
        };
        match created {
            Ok(()) => {
                if let (Some(mut lock), Some(made)) = (lock.as_ref(), identity(&path)) {
                    let _ = lock.set_len(0);
                    let _ = lock.rewind();
                    let _ = lock.write_all(made.as_bytes());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let mut recorded = String::new();
                if let Some(mut lock) = lock.as_ref() {
                    let _ = lock.rewind();
                    let _ = lock.read_to_string(&mut recorded);
                }
                if identity(&path).as_deref() != Some(recorded.as_str())
                    && std::fs::symlink_metadata(&path)
                        .is_ok_and(|found| found.file_type().is_symlink())
                {
                    release(placeholders);
                    return Err(format!(
                        "sandbox_unavailable: {} is a symbolic link",
                        path.display()
                    ));
                }
            }
            Err(error) => {
                release(placeholders);
                return Err(format!(
                    "sandbox_unavailable: placeholder {}: {error}",
                    path.display()
                ));
            }
        }
        placeholders.push(Placeholder { path, lock });
    }
    Ok(placeholders)
}

/// Removes placeholders no other sandbox still holds, when they are still the empty entries a sandbox created.
pub fn release(placeholders: Vec<Placeholder>) {
    use std::io::Read;
    use std::io::Seek;
    use std::os::fd::AsRawFd;
    for Placeholder { path, lock } in placeholders.into_iter().rev() {
        let Some(mut lock) = lock else {
            continue;
        };
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            continue;
        }
        let mut recorded = String::new();
        let _ = lock.rewind();
        let _ = lock.read_to_string(&mut recorded);
        if !recorded.is_empty() && identity(&path).as_deref() == Some(recorded.as_str()) {
            let removed = std::fs::remove_dir(&path).is_ok()
                || std::fs::metadata(&path).is_ok_and(|found| found.is_file() && found.len() == 0)
                    && std::fs::remove_file(&path).is_ok();
            if removed || std::fs::symlink_metadata(&path).is_err() {
                let _ = lock.set_len(0);
            }
        }
    }
}

const SECCOMP_FILTER_FLAG_NEW_LISTENER: libc::c_ulong = 1 << 3;

pub struct Enforced {
    /// The layers in force, such as `landlock-6 seccomp mounts`.
    pub layers: String,
    pub listener: Option<i32>,
}

pub fn summary() -> String {
    match probe() {
        Ok(abi) if pids_work() => {
            format!("Landlock {abi}, seccomp, private mounts, terminals and processes")
        }
        Ok(abi) if namespaces_work() => format!(
            "Landlock {abi}, seccomp, private mounts and terminals; other processes stay visible"
        ),
        Ok(abi) => {
            format!("Landlock {abi}, seccomp; no user namespaces, so the weaker fallback layer")
        }
        Err(error) => format!("unavailable: {error}"),
    }
}

fn boundary(policy: &Policy) -> Result<Enforced, String> {
    let mut layers = vec!["container-boundary".to_owned()];
    if policy.confine_files && mount_layer(policy, false)?.is_some() {
        layers.push("mounts".into());
    }
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!(
            "sandbox_unavailable: no_new_privs: {}",
            std::io::Error::last_os_error()
        ));
    }
    let network = if policy.loopback || !policy.unix_sockets.is_empty() {
        Network::All
    } else {
        policy.network
    };
    let rules = filter_rules(
        6,
        &Policy {
            network,
            ..Policy::default()
        },
        false,
    );
    match seccomp::load(&seccomp::program(&rules), 0) {
        Ok(_) => layers.insert(1, "seccomp".into()),
        Err(error) if network != Network::All => {
            return Err(format!(
                "sandbox_unavailable: no seccomp to deny the network: {error}"
            ));
        }
        Err(_) => {}
    }
    Ok(Enforced {
        layers: layers.join(" "),
        listener: None,
    })
}

pub fn enforce(policy: &Policy) -> Result<Enforced, String> {
    if policy.container_boundary {
        return boundary(policy);
    }
    let residual = if policy.confine_files {
        mount_layer(policy, false)?
    } else {
        None
    };
    confine(policy, residual, false)
}

/// Applies the policy inside the pid namespace `enter_isolation` created, as its first process.
pub(crate) fn enforce_isolated(policy: &Policy) -> Result<Enforced, String> {
    let residual = mount_layer(policy, true)?;
    mount_private_proc()?;
    confine(policy, residual, true)
}

fn confine(
    policy: &Policy,
    residual: Option<Vec<PathBuf>>,
    isolated: bool,
) -> Result<Enforced, String> {
    let abi = effective_abi(policy)?;
    let layered = residual.is_some();
    let private_terminals = residual
        .as_ref()
        .is_some_and(|residual| !residual.iter().any(|path| path == Path::new("/dev/pts")));
    let carved;
    let policy = if let Some(residual) = residual {
        let writes = canonical_roots(&policy.write);
        let kept = |paths: &[PathBuf]| -> Vec<PathBuf> {
            paths
                .iter()
                .filter(|path| {
                    residual.contains(path)
                        || linked(path, &writes)
                        || !inside(
                            &path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
                            &writes,
                        )
                })
                .cloned()
                .collect()
        };
        let mut protected = kept(&policy.protected);
        protected.extend(
            residual
                .iter()
                .filter(|path| *path == Path::new("/dev/pts"))
                .cloned(),
        );
        carved = Policy {
            read_only: kept(&policy.read_only),
            protected,
            ..policy.clone()
        };
        &carved
    } else if policy.confine_files {
        let mut protected = policy.protected.clone();
        protected.push("/dev/pts".into());
        carved = Policy {
            protected,
            ..policy.clone()
        };
        &carved
    } else {
        policy
    };
    let ruleset = if policy.confine_files {
        let scoped = landlock::SCOPE_SIGNAL
            | if policy.network == Network::None {
                landlock::SCOPE_ABSTRACT_UNIX_SOCKET
            } else {
                0
            };
        Some(landlock::Ruleset::new(
            abi,
            &path_rules(policy, private_terminals),
            policy.network != Network::All,
            scoped,
        )?)
    } else {
        None
    };
    let program = seccomp::program(&filter_rules(abi, policy, isolated));
    let listen = supervised(abi, policy, isolated);
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!(
            "sandbox_unavailable: no_new_privs: {}",
            std::io::Error::last_os_error()
        ));
    }
    if let Some(ruleset) = ruleset {
        ruleset.restrict_self()?;
    }
    let listener = if listen {
        // A signal must not restart a call the supervisor already took; kernels before 5.19 lack the flag.
        let wait = libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV;
        seccomp::load(&program, SECCOMP_FILTER_FLAG_NEW_LISTENER | wait).or_else(|error| {
            if error.raw_os_error() == Some(libc::EINVAL) {
                seccomp::load(&program, SECCOMP_FILTER_FLAG_NEW_LISTENER)
            } else {
                Err(error)
            }
        })
    } else {
        seccomp::load(&program, 0)
    }
    .map_err(|error| format!("sandbox_unavailable: seccomp: {error}"))?;
    let mut layers = vec!["seccomp".to_owned()];
    if listen {
        layers.push("supervisor".into());
    }
    if policy.confine_files {
        layers.insert(0, format!("landlock-{abi}"));
    }
    if layered {
        layers.push("mounts".into());
    }
    if isolated {
        layers.push("pids".into());
    }
    Ok(Enforced {
        layers: layers.join(" "),
        listener: listen.then_some(listener),
    })
}

fn single_threaded() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Threads:"))
                .map(|count| count.trim() == "1")
        })
        .unwrap_or(false)
}

/// Locks the calling process down for good; runs before any other thread exists because Landlock binds only the caller.
pub fn lock_runner(abi: Option<u32>) -> Result<(), String> {
    if !single_threaded() {
        return Err(
            "runner_sandbox_unavailable: the runner must lock down before starting threads".into(),
        );
    }
    let abi = effective_abi(&Policy {
        abi,
        ..Policy::default()
    })
    .map_err(|error| error.replacen("sandbox_unavailable", "runner_sandbox_unavailable", 1))?;
    let pid = std::process::id();
    let mut rules: Vec<PathRule> = [
        ("/sys/devices/system/cpu", landlock::READ),
        ("/dev/urandom", landlock::READ_FILE),
        ("/dev/random", landlock::READ_FILE),
        ("/dev/null", landlock::READ_FILE | landlock::WRITE_FILE),
    ]
    .into_iter()
    .map(|(path, access)| PathRule {
        path: path.into(),
        access,
    })
    .collect();
    rules.push(PathRule {
        path: PathBuf::from(format!("/proc/{pid}")),
        access: landlock::READ_FILE | landlock::READ_DIR,
    });
    let ruleset = landlock::Ruleset::new(
        abi,
        &rules,
        true,
        landlock::SCOPE_SIGNAL | landlock::SCOPE_ABSTRACT_UNIX_SOCKET,
    )?;
    let deny = seccomp::errno(libc::EPERM);
    let mut filter = filter_rules(abi, &Policy::default(), false);
    filter.extend(
        [
            libc::SYS_socket,
            libc::SYS_socketpair,
            libc::SYS_listen,
            libc::SYS_accept,
            libc::SYS_accept4,
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_tkill,
            libc::SYS_pidfd_open,
            libc::SYS_pidfd_send_signal,
            libc::SYS_pidfd_getfd,
        ]
        .into_iter()
        .map(|nr| Rule::always(nr, deny)),
    );
    #[cfg(target_arch = "x86_64")]
    filter.extend([
        Rule::always(libc::SYS_fork, deny),
        Rule::always(libc::SYS_vfork, deny),
    ]);
    filter.push(Rule {
        nr: libc::SYS_clone,
        tests: vec![Test::MaskedEq(0, libc::CLONE_THREAD as u32, 0)],
        action: deny,
    });
    filter.push(Rule {
        nr: libc::SYS_kill,
        tests: vec![Test::Ne(0, pid)],
        action: deny,
    });
    for nr in [
        libc::SYS_tgkill,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
    ] {
        filter.push(Rule {
            nr,
            tests: vec![Test::Ne(0, pid)],
            action: deny,
        });
    }
    if abi < 6 {
        filter.extend(signal_owners(Some(pid)));
    }
    let program = seccomp::program(&filter);
    let no_core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let failed = |step: &str| {
        format!(
            "runner_sandbox_unavailable: {step}: {}",
            std::io::Error::last_os_error()
        )
    };
    unsafe {
        if libc::setrlimit(libc::RLIMIT_CORE, &no_core) != 0 {
            return Err(failed("core limit"));
        }
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(failed("dumpable"));
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(failed("no_new_privs"));
        }
    }
    ruleset
        .restrict_self()
        .map_err(|error| error.replacen("sandbox_unavailable", "runner_sandbox_unavailable", 1))?;
    seccomp::load(&program, 0)
        .map_err(|error| format!("runner_sandbox_unavailable: seccomp: {error}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
