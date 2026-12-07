use crate::Policy;
use crate::linux::Placeholder;
use crate::linux::enforce;
use crate::linux::enforce_isolated;
use crate::linux::enter_isolation;
use crate::linux::release;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

const NOTIF_RECV: u64 = 0xc050_2100;
const NOTIF_SEND: u64 = 0xc018_2101;
const NOTIF_ID_VALID: u64 = 0x4008_2102;
const FORWARDED: &[i32] = &[
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGWINCH,
    libc::SIGALRM,
    libc::SIGCONT,
    libc::SIGTSTP,
    libc::SIGTTIN,
    libc::SIGTTOU,
    libc::SIGCHLD,
];

#[repr(C)]
#[derive(Clone, Copy)]
struct Data {
    nr: i32,
    arch: u32,
    pointer: u64,
    args: [u64; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Notification {
    id: u64,
    pid: u32,
    flags: u32,
    data: Data,
}

#[repr(C)]
struct Response {
    id: u64,
    val: i64,
    error: i32,
    flags: u32,
}

enum Verdict {
    Done,
    Error(i32),
}

struct Grants {
    loopback: bool,
    sockets: Vec<Pinned>,
    supervisor: i32,
}

struct Pinned {
    fd: i32,
    device: u64,
    inode: u64,
}

fn identity(stat: &libc::stat) -> (u64, u64) {
    (stat.st_dev, stat.st_ino)
}

/// Opens each granted socket once, so a path swapped later cannot redirect the grant.
fn pin(policy: &Policy) -> Result<Vec<Pinned>, String> {
    let writes: Vec<PathBuf> = policy
        .write
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    policy
        .unix_sockets
        .iter()
        .map(|path| {
            let refused =
                |why: &str| format!("sandbox_unavailable: socket {}: {why}", path.display());
            let parent = path
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .ok_or_else(|| refused("missing"))?;
            if writes
                .iter()
                .any(|root| parent.starts_with(root) && root != Path::new("/"))
            {
                return Err(refused("the command can write its directory"));
            }
            let name = std::ffi::CString::new(
                parent
                    .join(path.file_name().unwrap_or_default())
                    .as_os_str()
                    .as_bytes(),
            )
            .map_err(|_| refused("invalid path"))?;
            let fd = unsafe {
                libc::open(
                    name.as_ptr(),
                    libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(refused(&std::io::Error::last_os_error().to_string()));
            }
            let mut stat = MaybeUninit::<libc::stat>::zeroed();
            if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0
                || unsafe { stat.assume_init() }.st_mode & libc::S_IFMT != libc::S_IFSOCK
            {
                unsafe { libc::close(fd) };
                return Err(refused("not a socket"));
            }
            let (device, inode) = identity(&unsafe { stat.assume_init() });
            Ok(Pinned { fd, device, inode })
        })
        .collect()
}

/// Whether this process may copy a child's arguments and sockets; seccomp profiles such as Docker's default, Yama's stricter modes and enclosing sandboxes refuse it.
pub fn grants_available() -> bool {
    let probe = 7u64;
    let mut pair = [0; 2];
    unsafe {
        if libc::pipe2(pair.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return false;
        }
        let child = libc::fork();
        if child == 0 {
            libc::close(pair[1]);
            let mut byte = 0u8;
            libc::read(pair[0], (&raw mut byte).cast(), 1);
            libc::_exit(0);
        }
        libc::close(pair[0]);
        let mut copy = 0u64;
        let copied = child > 0
            && read(child, (&raw const probe) as u64, (&raw mut copy).cast(), 8)
            && copy == probe;
        let process = if copied {
            libc::syscall(libc::SYS_pidfd_open, child, 0) as i32
        } else {
            -1
        };
        let duplicate = if process >= 0 {
            libc::syscall(libc::SYS_pidfd_getfd, process, 0, 0) as i32
        } else {
            -1
        };
        for fd in [duplicate, process, pair[1]] {
            if fd >= 0 {
                libc::close(fd);
            }
        }
        if child > 0 {
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        duplicate >= 0
    }
}

/// Runs the program as a child under the policy and answers its socket grants and, below Landlock ABI 6, its signals.
pub fn supervise(
    policy: &Policy,
    program: &str,
    args: &[String],
    placeholders: Vec<Placeholder>,
    isolate: bool,
) -> ! {
    if (policy.loopback || !policy.unix_sockets.is_empty()) && !grants_available() {
        refuse(placeholders, "sandbox_unavailable: socket grants need process_vm_readv and pidfd_getfd, which this environment refuses (a container seccomp profile, Yama ptrace_scope 2 or 3, or an enclosing sandbox)".into());
    }
    let sockets = match pin(policy) {
        Ok(sockets) => sockets,
        Err(error) => refuse(placeholders, error),
    };
    let mut pair = [0; 2];
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            pair.as_mut_ptr(),
        )
    } != 0
    {
        refuse(
            placeholders,
            format!(
                "sandbox_unavailable: supervisor: {}",
                std::io::Error::last_os_error()
            ),
        );
    }
    let mut report = [-1; 2];
    if isolate && unsafe { libc::pipe2(report.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        refuse(
            placeholders,
            format!(
                "sandbox_unavailable: supervisor: {}",
                std::io::Error::last_os_error()
            ),
        );
    }
    let mask = signal_mask();
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
        if isolate {
            libc::fcntl(report[0], libc::F_SETOWN, libc::getpid());
            libc::fcntl(report[0], libc::F_SETFL, libc::O_ASYNC | libc::O_NONBLOCK);
        }
    }
    let parent = unsafe { libc::getpid() };
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let child = if isolate {
        unsafe {
            libc::syscall(
                libc::SYS_clone,
                libc::CLONE_NEWUSER | libc::CLONE_NEWPID | libc::SIGCHLD,
                0,
                0,
                0,
                0,
            ) as i32
        }
    } else {
        unsafe { libc::fork() }
    };
    if child < 0 {
        refuse(
            placeholders,
            format!(
                "sandbox_unavailable: supervisor: {}",
                std::io::Error::last_os_error()
            ),
        );
    }
    if child == 0 {
        unsafe {
            libc::close(pair[0]);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            let mut peer = libc::pollfd {
                fd: pair[1],
                events: 0,
                revents: 0,
            };
            if !isolate && libc::getppid() != parent || libc::poll(&mut peer, 1, 0) != 0 {
                libc::_exit(126);
            }
        }
        if isolate {
            unsafe { libc::close(report[0]) };
            enter_isolation(uid, gid).unwrap_or_else(|error| fail(error));
        }
        let enforced = if isolate {
            enforce_isolated(policy)
        } else {
            enforce(policy)
        }
        .unwrap_or_else(|error| fail(error));
        if let Some(listener) = enforced.listener {
            if let Err(error) = send_fd(pair[1], listener) {
                fail(format!("sandbox_unavailable: supervisor: {error}"));
            }
            unsafe { libc::close(listener) };
        }
        unsafe { libc::close(pair[1]) };
        if isolate {
            init(program, args, &enforced.layers, report[1])
        }
        unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut()) };
        exec(program, args, &enforced.layers)
    }
    unsafe { libc::close(pair[1]) };
    if isolate {
        unsafe { libc::close(report[1]) };
    }
    let listener = receive_fd(pair[0]);
    unsafe { libc::close(pair[0]) };
    if let Some(listener) = listener {
        let grants = Arc::new(Grants {
            loopback: policy.loopback,
            sockets,
            supervisor: parent,
        });
        std::thread::spawn(move || serve(listener, grants));
    }
    reap(child, &mask, placeholders, report[0])
}

fn signal_mask() -> libc::sigset_t {
    let mut mask = MaybeUninit::<libc::sigset_t>::uninit();
    unsafe {
        libc::sigemptyset(mask.as_mut_ptr());
        for signal in FORWARDED {
            libc::sigaddset(mask.as_mut_ptr(), *signal);
        }
        libc::sigaddset(mask.as_mut_ptr(), libc::SIGIO);
        mask.assume_init()
    }
}

/// The pid namespace's first process: runs the program, passes on signals sent to it, reaps orphans and reports the program's status.
fn init(program: &str, args: &[String], layers: &str, report: i32) -> ! {
    let mask = signal_mask();
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) };
    let child = unsafe { libc::fork() };
    if child < 0 {
        fail(format!(
            "sandbox_unavailable: init: {}",
            std::io::Error::last_os_error()
        ));
    }
    if child == 0 {
        unsafe {
            libc::close(report);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut());
        }
        exec(program, args, layers)
    }
    loop {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG | libc::WUNTRACED) };
            if pid <= 0 {
                break;
            }
            if pid == child {
                let stopped = libc::WIFSTOPPED(status);
                if stopped
                    && !(job_stop(status) && unsafe { libc::getpgid(child) == libc::getpgrp() })
                {
                    continue;
                }
                let record = [i32::from(stopped), status];
                unsafe {
                    libc::write(
                        report,
                        record.as_ptr().cast(),
                        std::mem::size_of_val(&record),
                    );
                }
                if !stopped {
                    unsafe { libc::_exit(0) };
                }
            }
        }
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        let signal = unsafe { libc::sigwaitinfo(&mask, info.as_mut_ptr()) };
        if signal <= 0 || signal == libc::SIGCHLD {
            continue;
        }
        let info = unsafe { info.assume_init() };
        if info.si_code == libc::SI_QUEUE
            || info.si_code != libc::SI_KERNEL && unsafe { info.si_pid() } != 0
        {
            unsafe { libc::kill(child, signal) };
        }
    }
}

pub fn exec(program: &str, args: &[String], layers: &str) -> ! {
    let error = std::process::Command::new(program)
        .args(args)
        .env("OMD_SANDBOX", layers)
        .exec();
    eprintln!("omd-sandbox: {program}: {error}");
    std::process::exit(if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

fn refuse(placeholders: Vec<Placeholder>, message: String) -> ! {
    release(placeholders);
    fail(message)
}

fn fail(message: String) -> ! {
    eprintln!("omd-sandbox: {message}");
    std::process::exit(126)
}

/// Reads the init's next record: whether the program stopped, and its wait status.
fn record(report: i32) -> Option<(bool, i32)> {
    let mut record = [0i32; 2];
    let size = std::mem::size_of_val(&record);
    (unsafe { libc::read(report, record.as_mut_ptr().cast(), size) } == size as isize)
        .then_some((record[0] != 0, record[1]))
}

fn reap(child: i32, mask: &libc::sigset_t, placeholders: Vec<Placeholder>, report: i32) -> ! {
    let mut placeholders = Some(placeholders);
    let group = unsafe { libc::getpgrp() };
    let mut reported = None;
    loop {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG | libc::WUNTRACED) };
            if pid <= 0 {
                break;
            }
            if pid != child {
                continue;
            }
            if libc::WIFSTOPPED(status) {
                if job_stop(status) && unsafe { libc::getpgid(child) } == group {
                    unsafe { libc::raise(libc::SIGSTOP) };
                }
                continue;
            }
            if report >= 0 {
                unsafe { libc::fcntl(report, libc::F_SETFL, 0) };
                while reported.is_none() {
                    match record(report) {
                        Some((false, last)) => reported = Some(last),
                        Some(_) => {}
                        None => break,
                    }
                }
            }
            let status = reported.unwrap_or(status);
            end_descendants();
            release(placeholders.take().unwrap_or_default());
            mirror(status);
        }
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        let signal = unsafe { libc::sigwaitinfo(mask, info.as_mut_ptr()) };
        if signal == libc::SIGIO {
            while let Some((stopped, last)) = record(report) {
                if !stopped {
                    reported = Some(last);
                } else if job_stop(last) {
                    unsafe { libc::raise(libc::SIGSTOP) };
                }
            }
            continue;
        }
        if signal <= 0 || signal == libc::SIGCHLD {
            continue;
        }
        let kernel = unsafe { info.assume_init() }.si_code == libc::SI_KERNEL;
        if signal == libc::SIGCONT || !kernel {
            if report >= 0 {
                queue(child, signal);
            } else {
                unsafe { libc::kill(child, signal) };
            }
        }
    }
}

/// Whether the program stopped for terminal job control, which its shell expects the whole job to follow.
fn job_stop(status: i32) -> bool {
    libc::WIFSTOPPED(status)
        && matches!(
            libc::WSTOPSIG(status),
            libc::SIGTSTP | libc::SIGTTIN | libc::SIGTTOU
        )
}

/// Sends a signal marked as queued, which tells the namespace's init it comes from the supervisor.
fn queue(pid: i32, signal: i32) {
    let mut info = [0i32; 32];
    info[0] = signal;
    info[2] = libc::SI_QUEUE;
    info[4] = unsafe { libc::getpid() };
    info[5] = unsafe { libc::getuid() } as i32;
    unsafe { libc::syscall(libc::SYS_rt_sigqueueinfo, pid, signal, info.as_ptr()) };
}

fn end_descendants() {
    let own = unsafe { libc::getpid() };
    loop {
        let orphans: Vec<i32> = std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|pid| status_field(*pid, "PPid:") == Some(own))
            .collect();
        if orphans.is_empty() {
            return;
        }
        for pid in &orphans {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        for pid in &orphans {
            unsafe { libc::waitpid(*pid, std::ptr::null_mut(), 0) };
        }
    }
}

fn mirror(status: i32) -> ! {
    if libc::WIFSIGNALED(status) {
        let signal = libc::WTERMSIG(status);
        unsafe {
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &limit);
            libc::signal(signal, libc::SIG_DFL);
            let mut only = MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(only.as_mut_ptr());
            libc::sigaddset(only.as_mut_ptr(), signal);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, only.as_ptr(), std::ptr::null_mut());
            libc::raise(signal);
        }
        std::process::exit(128 + signal);
    }
    std::process::exit(libc::WEXITSTATUS(status))
}

fn send_fd(socket: i32, fd: i32) -> std::io::Result<()> {
    let mut byte = [0u8; 1];
    let mut space = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(4) } as _;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(4) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), fd);
        if libc::sendmsg(socket, &message, 0) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

fn receive_fd(socket: i32) -> Option<i32> {
    let mut byte = [0u8; 1];
    let mut space = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = space.len() as _;
    unsafe {
        if libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) <= 0 {
            return None;
        }
        let header = libc::CMSG_FIRSTHDR(&message);
        (!header.is_null() && (*header).cmsg_type == libc::SCM_RIGHTS)
            .then(|| std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<i32>()))
    }
}

fn serve(listener: i32, grants: Arc<Grants>) {
    loop {
        let mut request = MaybeUninit::<Notification>::zeroed();
        if unsafe { libc::ioctl(listener, NOTIF_RECV as _, request.as_mut_ptr()) } != 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR | libc::ENOENT) => continue,
                _ => return,
            }
        }
        let request = unsafe { request.assume_init() };
        let nr = i64::from(request.data.nr);
        if nr == libc::SYS_listen {
            answer(listener, request.id, listen_call(listener, &request));
        } else if nr == libc::SYS_connect || nr == libc::SYS_bind {
            let grants = grants.clone();
            std::thread::spawn(move || {
                let verdict = socket_call(listener, &request, &grants, nr == libc::SYS_bind);
                answer(listener, request.id, verdict);
            });
        } else {
            answer(
                listener,
                request.id,
                signal_call(listener, &request, &grants),
            );
        }
    }
}

fn answer(listener: i32, id: u64, verdict: Verdict) {
    let error = match verdict {
        Verdict::Done => 0,
        Verdict::Error(code) => -code,
    };
    let response = Response {
        id,
        val: 0,
        error,
        flags: 0,
    };
    unsafe { libc::ioctl(listener, NOTIF_SEND as _, &response) };
}

fn still_waiting(listener: i32, id: u64) -> bool {
    unsafe { libc::ioctl(listener, NOTIF_ID_VALID as _, &id) == 0 }
}

fn status_field(pid: i32, name: &str) -> Option<i32> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|value| value.trim().parse().ok())
}

fn inside(grants: &Grants, pid: i32) -> bool {
    let mut current = pid;
    for _ in 0..4096 {
        if current <= 1 {
            return false;
        }
        let Some(parent) = status_field(current, "PPid:") else {
            return false;
        };
        if parent == grants.supervisor {
            return true;
        }
        current = parent;
    }
    false
}

fn signal_call(listener: i32, request: &Notification, grants: &Grants) -> Verdict {
    let pid = request.pid as i32;
    let [first, second, third, ..] = request.data.args;
    let (first, signal) = (first as i32, second as i32);
    let outcome = match i64::from(request.data.nr) {
        libc::SYS_pidfd_send_signal => return Verdict::Error(libc::ENOSYS),
        libc::SYS_kill if first == -1 => return Verdict::Error(libc::EPERM),
        libc::SYS_kill if first <= 0 => {
            let group = if first == 0 {
                unsafe { libc::getpgid(pid) }
            } else {
                -first
            };
            if group <= 0 || !inside(grants, group) && group != grants.supervisor {
                return Verdict::Error(libc::EPERM);
            }
            if !still_waiting(listener, request.id) {
                return Verdict::Error(libc::ESRCH);
            }
            unsafe { libc::kill(-group, signal) }
        }
        libc::SYS_kill => return to_process(listener, request, grants, first, signal, None),
        libc::SYS_rt_sigqueueinfo => {
            let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
            if !read(
                pid,
                third,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<libc::siginfo_t>(),
            ) {
                return Verdict::Error(libc::EFAULT);
            }
            return to_process(
                listener,
                request,
                grants,
                first,
                signal,
                Some(unsafe { info.assume_init() }),
            );
        }
        number => {
            let (group, thread, signal) = if number == libc::SYS_tkill {
                (status_field(first, "Tgid:").unwrap_or(-1), first, signal)
            } else {
                (first, second as i32, third as i32)
            };
            if number == libc::SYS_rt_tgsigqueueinfo {
                return Verdict::Error(libc::EPERM);
            }
            if !inside(grants, group) || status_field(thread, "Tgid:") != Some(group) {
                return Verdict::Error(libc::EPERM);
            }
            if !still_waiting(listener, request.id) {
                return Verdict::Error(libc::ESRCH);
            }
            unsafe { libc::syscall(libc::SYS_tgkill, group, thread, signal) as i32 }
        }
    };
    if outcome == 0 {
        Verdict::Done
    } else {
        Verdict::Error(errno())
    }
}

fn to_process(
    listener: i32,
    request: &Notification,
    grants: &Grants,
    target: i32,
    signal: i32,
    info: Option<libc::siginfo_t>,
) -> Verdict {
    let process = unsafe { libc::syscall(libc::SYS_pidfd_open, target, 0) as i32 };
    if process < 0 {
        return Verdict::Error(errno());
    }
    let verdict = if !inside(grants, target) {
        Verdict::Error(libc::EPERM)
    } else if !still_waiting(listener, request.id) {
        Verdict::Error(libc::ESRCH)
    } else {
        let info = info
            .as_ref()
            .map_or(std::ptr::null(), |info| info as *const libc::siginfo_t);
        if unsafe { libc::syscall(libc::SYS_pidfd_send_signal, process, signal, info, 0) } == 0 {
            Verdict::Done
        } else {
            Verdict::Error(errno())
        }
    };
    unsafe { libc::close(process) };
    verdict
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

fn read(pid: i32, address: u64, into: *mut libc::c_void, length: usize) -> bool {
    let local = libc::iovec {
        iov_base: into,
        iov_len: length,
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: length,
    };
    unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) == length as isize }
}

fn borrow_socket(pid: i32, fd: i32) -> Result<i32, i32> {
    let group = status_field(pid, "Tgid:").ok_or(libc::ESRCH)?;
    unsafe {
        let process = libc::syscall(libc::SYS_pidfd_open, group, 0) as i32;
        if process < 0 {
            return Err(errno());
        }
        let socket = libc::syscall(libc::SYS_pidfd_getfd, process, fd, 0) as i32;
        let error = errno();
        libc::close(process);
        if socket < 0 { Err(error) } else { Ok(socket) }
    }
}

fn listen_call(listener: i32, request: &Notification) -> Verdict {
    let socket = match borrow_socket(request.pid as i32, request.data.args[0] as i32) {
        Ok(socket) => socket,
        Err(error) => return Verdict::Error(error),
    };
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let named = unsafe { libc::getsockname(socket, (&raw mut storage).cast(), &mut length) } == 0;
    let verdict = if !named || loopback(&storage).is_none() {
        Verdict::Error(libc::EPERM)
    } else if !still_waiting(listener, request.id) {
        Verdict::Error(libc::ESRCH)
    } else if unsafe { libc::listen(socket, request.data.args[1] as i32) } == 0 {
        Verdict::Done
    } else {
        Verdict::Error(errno())
    };
    unsafe { libc::close(socket) };
    verdict
}

/// The address when it names a loopback interface.
fn loopback(storage: &libc::sockaddr_storage) -> Option<()> {
    match i32::from(storage.ss_family) {
        libc::AF_INET => {
            let ip: &libc::sockaddr_in =
                unsafe { &*(storage as *const libc::sockaddr_storage).cast() };
            (u32::from_be(ip.sin_addr.s_addr) >> 24 == 127).then_some(())
        }
        libc::AF_INET6 => {
            let ip: &libc::sockaddr_in6 =
                unsafe { &*(storage as *const libc::sockaddr_storage).cast() };
            let address = std::net::Ipv6Addr::from(ip.sin6_addr.s6_addr);
            (address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback()))
            .then_some(())
        }
        _ => None,
    }
}

fn socket_call(listener: i32, request: &Notification, grants: &Grants, bind: bool) -> Verdict {
    let pid = request.pid as i32;
    let [fd, address, length, ..] = request.data.args;
    let length = length as u32 as usize;
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    if !(2..=std::mem::size_of::<libc::sockaddr_storage>()).contains(&length) {
        return Verdict::Error(libc::EINVAL);
    }
    if !read(pid, address, (&raw mut storage).cast(), length) {
        return Verdict::Error(libc::EFAULT);
    }
    if !still_waiting(listener, request.id) {
        return Verdict::Error(libc::ESRCH);
    }
    let target = match i32::from(storage.ss_family) {
        libc::AF_UNIX if length > std::mem::size_of::<libc::sockaddr_un>() => {
            return Verdict::Error(libc::EINVAL);
        }
        libc::AF_UNIX if !bind => unix_target(pid, &storage, length, grants),
        libc::AF_INET | libc::AF_INET6 if grants.loopback => {
            loopback(&storage).map(|()| (storage, length))
        }
        _ => None,
    };
    let Some((target, length)) = target else {
        return Verdict::Error(libc::EPERM);
    };
    let socket = match borrow_socket(pid, fd as i32) {
        Ok(socket) => socket,
        Err(error) => return Verdict::Error(error),
    };
    unsafe {
        let pointer = (&raw const target).cast::<libc::sockaddr>();
        let result = if bind {
            libc::bind(socket, pointer, length as u32)
        } else {
            libc::connect(socket, pointer, length as u32)
        };
        let error = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        libc::close(socket);
        if result == 0 {
            Verdict::Done
        } else {
            Verdict::Error(error)
        }
    }
}

fn unix_target(
    pid: i32,
    storage: &libc::sockaddr_storage,
    length: usize,
    grants: &Grants,
) -> Option<(libc::sockaddr_storage, usize)> {
    let unix: &libc::sockaddr_un = unsafe { &*(storage as *const libc::sockaddr_storage).cast() };
    let bytes: Vec<u8> = unix.sun_path[..length - 2]
        .iter()
        .map(|byte| byte.to_ne_bytes()[0])
        .take_while(|byte| *byte != 0)
        .collect();
    if bytes.is_empty() {
        return None;
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&bytes));
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()?
            .join(path)
    };
    let (device, inode) = std::fs::metadata(&path).ok().map(|found| {
        use std::os::unix::fs::MetadataExt;
        (found.dev(), found.ino())
    })?;
    let pinned = grants
        .sockets
        .iter()
        .find(|pinned| pinned.device == device && pinned.inode == inode)?;
    let name = format!("/proc/self/fd/{}", pinned.fd);
    let mut target: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let out: &mut libc::sockaddr_un = unsafe { &mut *(&raw mut target).cast() };
    out.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in out.sun_path.iter_mut().zip(name.as_bytes()) {
        *slot = *byte as libc::c_char;
    }
    Some((
        target,
        std::mem::size_of::<libc::sa_family_t>() + name.len() + 1,
    ))
}
