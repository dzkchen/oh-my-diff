use crate::Policy;
use crate::linux::enforce;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

const NOTIF_RECV: u64 = 0xc050_2100;
const NOTIF_SEND: u64 = 0xc018_2101;
const NOTIF_ID_VALID: u64 = 0x4008_2102;
const FLAG_CONTINUE: u32 = 1;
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
    Continue,
    Done,
    Error(i32),
}

struct Grants {
    loopback: bool,
    sockets: Vec<PathBuf>,
    supervisor: i32,
}

/// Runs the program as a child under the policy and answers its socket grants and, below Landlock ABI 6, its signals.
pub fn supervise(policy: &Policy, program: &str, args: &[String]) -> ! {
    let mut pair = [0; 2];
    if unsafe {
        libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr())
    } != 0
    {
        fail(format!("sandbox_unavailable: supervisor: {}", std::io::Error::last_os_error()));
    }
    let parent = unsafe { libc::getpid() };
    let child = unsafe { libc::fork() };
    if child < 0 {
        fail(format!("sandbox_unavailable: supervisor: {}", std::io::Error::last_os_error()));
    }
    if child == 0 {
        unsafe {
            libc::close(pair[0]);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if libc::getppid() != parent {
                libc::_exit(126);
            }
        }
        let enforced = enforce(policy).unwrap_or_else(|error| fail(error));
        if let Some(listener) = enforced.listener {
            if let Err(error) = send_fd(pair[1], listener) {
                fail(format!("sandbox_unavailable: supervisor: {error}"));
            }
            unsafe { libc::close(listener) };
        }
        unsafe { libc::close(pair[1]) };
        exec(program, args, &enforced.layers)
    }
    unsafe { libc::close(pair[1]) };
    let listener = receive_fd(pair[0]);
    unsafe { libc::close(pair[0]) };
    let mut mask = MaybeUninit::<libc::sigset_t>::uninit();
    let mask = unsafe {
        libc::sigemptyset(mask.as_mut_ptr());
        for signal in FORWARDED {
            libc::sigaddset(mask.as_mut_ptr(), *signal);
        }
        let mask = mask.assume_init();
        libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
        mask
    };
    if let Some(listener) = listener {
        let grants = Arc::new(Grants {
            loopback: policy.loopback,
            sockets: policy.unix_sockets.iter().filter_map(|path| path.canonicalize().ok()).collect(),
            supervisor: parent,
        });
        std::thread::spawn(move || serve(listener, grants));
    }
    reap(child, &mask)
}

pub fn exec(program: &str, args: &[String], layers: &str) -> ! {
    let error = std::process::Command::new(program).args(args).env("OMD_SANDBOX", layers).exec();
    eprintln!("omd-sandbox: {program}: {error}");
    std::process::exit(if error.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 })
}

fn fail(message: String) -> ! {
    eprintln!("omd-sandbox: {message}");
    std::process::exit(126)
}

fn reap(child: i32, mask: &libc::sigset_t) -> ! {
    let group = unsafe { libc::getpgrp() };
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
                if unsafe { libc::getpgid(child) } == group {
                    unsafe { libc::raise(libc::SIGSTOP) };
                }
                continue;
            }
            mirror(status);
        }
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        let signal = unsafe { libc::sigwaitinfo(mask, info.as_mut_ptr()) };
        if signal <= 0 || signal == libc::SIGCHLD {
            continue;
        }
        let kernel = unsafe { info.assume_init() }.si_code == libc::SI_KERNEL;
        if signal == libc::SIGCONT || (!kernel && unsafe { libc::getpgid(child) } != group) {
            unsafe { libc::kill(child, signal) };
        }
    }
}

fn mirror(status: i32) -> ! {
    if libc::WIFSIGNALED(status) {
        let signal = libc::WTERMSIG(status);
        unsafe {
            let limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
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
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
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
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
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
        if nr == libc::SYS_connect || nr == libc::SYS_bind {
            let grants = grants.clone();
            std::thread::spawn(move || {
                let verdict = socket_call(listener, &request, &grants, nr == libc::SYS_bind);
                answer(listener, request.id, verdict);
            });
        } else {
            answer(listener, request.id, signal_call(listener, &request, &grants));
        }
    }
}

fn answer(listener: i32, id: u64, verdict: Verdict) {
    let (error, flags) = match verdict {
        Verdict::Continue => (0, FLAG_CONTINUE),
        Verdict::Done => (0, 0),
        Verdict::Error(code) => (-code, 0),
    };
    let response = Response { id, val: 0, error, flags };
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
    let first = request.data.args[0] as i32;
    let allowed = match i64::from(request.data.nr) {
        libc::SYS_pidfd_send_signal => return Verdict::Error(libc::ENOSYS),
        libc::SYS_kill if first == 0 => true,
        libc::SYS_kill if first == -1 => false,
        libc::SYS_kill if first < -1 => inside(grants, -first),
        libc::SYS_tkill => status_field(first, "Tgid:").is_some_and(|group| inside(grants, group)),
        _ => inside(grants, first),
    };
    if !allowed {
        return Verdict::Error(libc::EPERM);
    }
    if still_waiting(listener, request.id) { Verdict::Continue } else { Verdict::Error(libc::ESRCH) }
}

fn socket_call(listener: i32, request: &Notification, grants: &Grants, bind: bool) -> Verdict {
    let pid = request.pid as i32;
    let [fd, address, length, ..] = request.data.args;
    let length = length as usize;
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    if !(2..=std::mem::size_of::<libc::sockaddr_storage>()).contains(&length) {
        return Verdict::Error(libc::EINVAL);
    }
    let local = libc::iovec { iov_base: (&raw mut storage).cast(), iov_len: length };
    let remote = libc::iovec { iov_base: address as *mut libc::c_void, iov_len: length };
    if unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) } != length as isize {
        return Verdict::Error(libc::EFAULT);
    }
    if !still_waiting(listener, request.id) {
        return Verdict::Error(libc::ESRCH);
    }
    let target = match i32::from(storage.ss_family) {
        libc::AF_UNIX if !bind => unix_target(pid, &storage, length, grants),
        libc::AF_INET if grants.loopback => {
            let ip: &libc::sockaddr_in = unsafe { &*(&raw const storage).cast() };
            (u32::from_be(ip.sin_addr.s_addr) >> 24 == 127).then_some((storage, length))
        }
        libc::AF_INET6 if grants.loopback => {
            let ip: &libc::sockaddr_in6 = unsafe { &*(&raw const storage).cast() };
            let address = std::net::Ipv6Addr::from(ip.sin6_addr.s6_addr);
            let loopback = address.is_loopback()
                || address.to_ipv4_mapped().is_some_and(|mapped| mapped.is_loopback());
            loopback.then_some((storage, length))
        }
        _ => None,
    };
    let Some((target, length)) = target else {
        return Verdict::Error(libc::EPERM);
    };
    let Some(group) = status_field(pid, "Tgid:") else {
        return Verdict::Error(libc::ESRCH);
    };
    unsafe {
        let process = libc::syscall(libc::SYS_pidfd_open, group, 0) as i32;
        if process < 0 {
            return Verdict::Error(libc::ESRCH);
        }
        let socket = libc::syscall(libc::SYS_pidfd_getfd, process, fd as i32, 0) as i32;
        let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EBADF);
        libc::close(process);
        if socket < 0 {
            return Verdict::Error(error);
        }
        let pointer = (&raw const target).cast::<libc::sockaddr>();
        let result = if bind {
            libc::bind(socket, pointer, length as u32)
        } else {
            libc::connect(socket, pointer, length as u32)
        };
        let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        libc::close(socket);
        if result == 0 { Verdict::Done } else { Verdict::Error(error) }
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
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    if bytes.is_empty() {
        return None;
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&bytes));
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?.join(path)
    };
    let canonical = path.canonicalize().ok()?;
    if !grants.sockets.contains(&canonical) {
        return None;
    }
    let name = canonical.as_os_str().as_bytes();
    let mut target: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let out: &mut libc::sockaddr_un = unsafe { &mut *(&raw mut target).cast() };
    if name.len() >= out.sun_path.len() {
        return None;
    }
    out.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in out.sun_path.iter_mut().zip(name) {
        *slot = *byte as libc::c_char;
    }
    Some((target, std::mem::size_of::<libc::sa_family_t>() + name.len() + 1))
}
