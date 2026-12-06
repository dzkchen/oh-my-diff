use crate::Network;
use crate::Policy;
use crate::landlock;
use crate::landlock::Carve;
use crate::seccomp;
use crate::seccomp::Rule;
use crate::seccomp::Test;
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
    "/dev/pts",
];

const TERMINAL_IOCTLS: &[u32] = &[
    0x5401, 0x5402, 0x5403, 0x5404, 0x5405, 0x5406, 0x5407, 0x5408, 0x5409, 0x540a, 0x540b,
    0x540e, 0x540f, 0x5410, 0x5411, 0x5413, 0x5414, 0x5415, 0x541b, 0x5421, 0x5422, 0x5429,
    0x5441, 0x5450, 0x5451, 0x5452, 0x5460, 0x802c_542a, 0x402c_542b, 0x402c_542c, 0x402c_542d,
    0x8004_5430, 0x4004_5431, 0x8008_6601, 0x4004_9409, 0x4020_940d, 0xc018_9436, 0xc020_660b,
];
const TIOCSTI: u32 = 0x5412;
const TIOCLINUX: u32 = 0x541c;

pub use crate::supervisor::exec;
pub use crate::supervisor::supervise;

/// Whether the policy runs its program under the user-notification supervisor.
pub fn needs_supervisor(policy: &Policy) -> bool {
    effective_abi(policy).is_ok_and(|abi| supervised(abi, policy))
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

pub fn path_rules(policy: &Policy) -> Vec<PathRule> {
    let mut roots: Vec<(PathBuf, u64)> = Vec::new();
    if policy.full_read {
        roots.push(("/".into(), landlock::READ));
    }
    roots.extend(policy.read.iter().map(|path| (path.clone(), landlock::READ)));
    roots.extend(policy.write.iter().map(|path| (path.clone(), landlock::WRITE)));
    let carve = Carve::new(&policy.protected, &policy.read_only);
    let mut rules = landlock::compile(&roots, &carve);
    rules.extend(
        DEVICES
            .iter()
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
pub fn supervised(abi: u32, policy: &Policy) -> bool {
    policy.confine_files
        && policy.network == Network::None
        && (policy.loopback || !policy.unix_sockets.is_empty() || abi < 6)
}

const SIGNALS: &[i64] = &[
    libc::SYS_kill,
    libc::SYS_tkill,
    libc::SYS_tgkill,
    libc::SYS_rt_sigqueueinfo,
    libc::SYS_rt_tgsigqueueinfo,
    libc::SYS_pidfd_send_signal,
];

pub(crate) fn filter_rules(abi: u32, policy: &Policy) -> Vec<Rule> {
    let network = policy.network;
    let supervised = supervised(abi, policy);
    let deny = seccomp::errno(libc::EPERM);
    let mut rules: Vec<Rule> = [
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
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
        libc::SYS_kexec_file_load,
    ]
    .into_iter()
    .map(|nr| Rule::always(nr, deny))
    .collect();
    rules.push(Rule { nr: libc::SYS_ioctl, tests: vec![Test::Eq(1, TIOCSTI)], action: deny });
    rules.push(Rule { nr: libc::SYS_ioctl, tests: vec![Test::Eq(1, TIOCLINUX)], action: deny });
    if abi < 3 {
        rules.push(Rule::always(libc::SYS_truncate, deny));
    }
    if abi < 5 {
        rules.push(Rule {
            nr: libc::SYS_ioctl,
            tests: TERMINAL_IOCTLS.iter().map(|request| Test::Ne(1, *request)).collect(),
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
                }
            }
            rules.push(Rule { nr: libc::SYS_socket, tests: domains, action: deny });
            rules.push(Rule {
                nr: libc::SYS_socket,
                tests: vec![
                    Test::Eq(0, libc::AF_UNIX as u32),
                    Test::MaskedNe(1, 0xf, libc::SOCK_STREAM as u32),
                    Test::MaskedNe(1, 0xf, libc::SOCK_SEQPACKET as u32),
                ],
                action: deny,
            });
            let granted = policy.loopback || !policy.unix_sockets.is_empty();
            rules.push(Rule::always(
                libc::SYS_connect,
                if supervised && granted { RET_USER_NOTIF } else { deny },
            ));
            rules.push(Rule::always(
                libc::SYS_bind,
                if supervised && policy.loopback { RET_USER_NOTIF } else { deny },
            ));
        }
    }
    if supervised && abi < 6 {
        rules.extend(SIGNALS.iter().map(|nr| Rule::always(*nr, RET_USER_NOTIF)));
    }
    rules
}

fn path_bytes(path: &std::path::Path) -> Option<std::ffi::CString> {
    std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())).ok()
}

fn mount(source: Option<&std::ffi::CStr>, target: &std::ffi::CStr, kind: Option<&std::ffi::CStr>, flags: libc::c_ulong, data: Option<&std::ffi::CStr>) -> bool {
    let pointer = |value: Option<&std::ffi::CStr>| value.map_or(std::ptr::null(), std::ffi::CStr::as_ptr);
    unsafe { libc::mount(pointer(source), target.as_ptr(), pointer(kind), flags, pointer(data).cast()) == 0 }
}

fn read_only_bind(path: &std::path::Path) -> bool {
    let Some(target) = path_bytes(path) else {
        return false;
    };
    if !mount(Some(&target), &target, None, libc::MS_BIND | libc::MS_REC, None) {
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
        (libc::ST_RELATIME, libc::MS_RELATIME),
    ]
    .into_iter()
    .filter(|(stat, _)| flags & stat != 0)
    .fold(0, |all, (_, mount)| all | mount);
    mount(None, &target, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | locked, None)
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
        && mount(None, target, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None)
}

/// Read-only subpaths and protected paths under write grants need a private mount namespace: Landlock cannot take a right back below a granted directory.
fn mount_layer(policy: &Policy) -> bool {
    let canonical = |paths: &[PathBuf]| -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = paths.iter().filter_map(|path| path.canonicalize().ok()).collect();
        paths.sort();
        paths.dedup();
        paths
    };
    let read_only = canonical(&policy.read_only);
    let hidden = canonical(&policy.protected);
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } != 0 {
        return false;
    }
    let mapped = std::fs::write("/proc/self/setgroups", "deny").is_ok()
        && std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).is_ok()
        && std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).is_ok()
        && mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE, None);
    mapped && read_only.iter().all(|path| read_only_bind(path)) && hidden.iter().all(|path| hide(path))
}

const SECCOMP_FILTER_FLAG_NEW_LISTENER: libc::c_ulong = 1 << 3;

pub struct Enforced {
    /// The layers in force, such as `landlock-6 seccomp mounts`.
    pub layers: String,
    pub listener: Option<i32>,
}

/// Applies the policy to the calling process.
pub fn enforce(policy: &Policy) -> Result<Enforced, String> {
    let abi = effective_abi(policy)?;
    let layered = policy.confine_files
        && policy.write.iter().any(|root| {
            policy
                .read_only
                .iter()
                .chain(&policy.protected)
                .any(|path| path.starts_with(root))
        })
        && mount_layer(policy);
    let carved;
    let policy = if layered {
        carved = Policy { read_only: Vec::new(), protected: Vec::new(), ..policy.clone() };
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
            &path_rules(policy),
            policy.network != Network::All,
            scoped,
        )?)
    } else {
        None
    };
    let program = seccomp::program(&filter_rules(abi, policy));
    let listen = supervised(abi, policy);
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!(
            "sandbox_unavailable: no_new_privs: {}",
            std::io::Error::last_os_error()
        ));
    }
    if let Some(ruleset) = ruleset {
        ruleset.restrict_self()?;
    }
    let listener = seccomp::load(&program, if listen { SECCOMP_FILTER_FLAG_NEW_LISTENER } else { 0 })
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
    Ok(Enforced { layers: layers.join(" "), listener: listen.then_some(listener) })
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
        return Err("runner_sandbox_unavailable: the runner must lock down before starting threads".into());
    }
    let abi = effective_abi(&Policy { abi, ..Policy::default() })
        .map_err(|error| error.replacen("sandbox_unavailable", "runner_sandbox_unavailable", 1))?;
    let pid = std::process::id();
    let mut rules: Vec<PathRule> = [
        ("/sys/devices/system/cpu", landlock::READ),
        ("/dev/urandom", landlock::READ_FILE),
        ("/dev/random", landlock::READ_FILE),
        ("/dev/null", landlock::READ_FILE | landlock::WRITE_FILE),
    ]
    .into_iter()
    .map(|(path, access)| PathRule { path: path.into(), access })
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
    let mut filter = filter_rules(abi, &Policy::default());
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
    filter.extend([Rule::always(libc::SYS_fork, deny), Rule::always(libc::SYS_vfork, deny)]);
    filter.push(Rule::always(libc::SYS_clone3, seccomp::errno(libc::ENOSYS)));
    filter.push(Rule {
        nr: libc::SYS_clone,
        tests: vec![Test::MaskedEq(0, libc::CLONE_THREAD as u32, 0)],
        action: deny,
    });
    filter.push(Rule {
        nr: libc::SYS_kill,
        tests: vec![Test::Ne(0, pid), Test::Ne(0, 0)],
        action: deny,
    });
    for nr in [libc::SYS_tgkill, libc::SYS_rt_sigqueueinfo, libc::SYS_rt_tgsigqueueinfo] {
        filter.push(Rule { nr, tests: vec![Test::Ne(0, pid)], action: deny });
    }
    let program = seccomp::program(&filter);
    let no_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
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
    seccomp::load(&program, 0).map_err(|error| format!("runner_sandbox_unavailable: seccomp: {error}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
