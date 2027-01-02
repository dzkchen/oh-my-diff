use std::fs;
use std::io;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

pub(crate) type Pipe = fs::File;

pub(crate) struct Child {
    pid: libc::pid_t,
    session: bool,
    status: Option<ExitStatus>,
    pub(crate) stdin: Option<fs::File>,
    pub(crate) stdout: Option<fs::File>,
    pub(crate) stderr: Option<fs::File>,
}

impl Child {
    pub(crate) fn id(&self) -> u32 {
        self.pid as u32
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            let mut status = 0;
            match unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) } {
                0 => {}
                -1 => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
                _ => self.status = Some(ExitStatus::from_raw(status)),
            }
        }
        Ok(self.status)
    }

    pub(crate) fn kill(&mut self) {
        if let Some(pid) = rustix::process::Pid::from_raw(self.pid) {
            if self.session {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
            if self.status.is_none() {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
        while matches!(self.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Ends what the program left running in its session after it exited.
    pub(crate) fn kill_tree(&self) {
        if let Some(pid) = rustix::process::Pid::from_raw(self.pid) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        while self.status.is_none() {
            let mut status = 0;
            if unsafe { libc::waitpid(self.pid, &mut status, 0) } == -1 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            } else {
                self.status = Some(ExitStatus::from_raw(status));
            }
        }
        Ok(self.status.unwrap_or_default())
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Starts `command` with only its standard streams, as the leader of a new session without a controlling terminal when `session`; its environment must already be cleared and set in full.
/// On macOS `POSIX_SPAWN_SETSID` does this without forking the multithreaded host, which a `pre_exec` hook would make std do, and `POSIX_SPAWN_CLOEXEC_DEFAULT` keeps the host's other descriptors, whose close-on-exec flag is set only after they open, out of the child.
#[cfg(target_os = "macos")]
pub(crate) fn spawn_child(command: &Command, stdin: bool, session: bool) -> io::Result<Child> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::fd::FromRawFd;
    use std::os::fd::OwnedFd;
    use std::os::unix::ffi::OsStrExt;
    const POSIX_SPAWN_SETSID: libc::c_int = 0x0400;
    unsafe extern "C" {
        fn posix_spawn_file_actions_addchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            path: *const libc::c_char,
        ) -> libc::c_int;
    }
    let text = |bytes: &[u8]| {
        CString::new(bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let check = |code: libc::c_int| match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    };
    let pipe = || -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for end in [&ends.0, &ends.1] {
            if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(ends)
    };
    let program = text(command.get_program().as_bytes())?;
    let argv = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|argument| text(argument.as_bytes()))
        .collect::<io::Result<Vec<_>>>()?;
    let envp = command
        .get_envs()
        .filter_map(|(name, value)| {
            value.map(|value| text(&[name.as_bytes(), b"=", value.as_bytes()].concat()))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let cwd = command
        .get_current_dir()
        .map(|cwd| text(cwd.as_os_str().as_bytes()))
        .transpose()?;
    let null = text(b"/dev/null")?;
    let input = stdin.then(pipe).transpose()?;
    let (stdout, stderr) = (pipe()?, pipe()?);
    let pointers = |values: &[CString]| {
        values
            .iter()
            .map(|value| value.as_ptr().cast_mut())
            .chain(std::iter::once(std::ptr::null_mut()))
            .collect::<Vec<_>>()
    };
    let (argv_pointers, envp_pointers) = (pointers(&argv), pointers(&envp));
    let mut pid = 0;
    unsafe {
        let mut attributes: libc::posix_spawnattr_t = std::ptr::null_mut();
        let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        check(libc::posix_spawnattr_init(&mut attributes))?;
        check(libc::posix_spawn_file_actions_init(&mut actions))?;
        let spawned = (|| {
            let mut empty: libc::sigset_t = std::mem::zeroed();
            let mut pipe_signal: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            libc::sigemptyset(&mut pipe_signal);
            libc::sigaddset(&mut pipe_signal, libc::SIGPIPE);
            check(libc::posix_spawnattr_setsigmask(&mut attributes, &empty))?;
            check(libc::posix_spawnattr_setsigdefault(
                &mut attributes,
                &pipe_signal,
            ))?;
            check(libc::posix_spawnattr_setflags(
                &mut attributes,
                (if session { POSIX_SPAWN_SETSID } else { 0 }
                    | libc::POSIX_SPAWN_SETSIGMASK
                    | libc::POSIX_SPAWN_SETSIGDEF
                    | libc::POSIX_SPAWN_CLOEXEC_DEFAULT) as libc::c_short,
            ))?;
            match &input {
                Some((read, _)) => check(libc::posix_spawn_file_actions_adddup2(
                    &mut actions,
                    read.as_raw_fd(),
                    0,
                ))?,
                None => check(libc::posix_spawn_file_actions_addopen(
                    &mut actions,
                    0,
                    null.as_ptr(),
                    libc::O_RDONLY,
                    0,
                ))?,
            }
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions,
                stdout.1.as_raw_fd(),
                1,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions,
                stderr.1.as_raw_fd(),
                2,
            ))?;
            if let Some(cwd) = &cwd {
                check(posix_spawn_file_actions_addchdir_np(
                    &mut actions,
                    cwd.as_ptr(),
                ))?;
            }
            check(libc::posix_spawnp(
                &mut pid,
                program.as_ptr(),
                &actions,
                &attributes,
                argv_pointers.as_ptr(),
                envp_pointers.as_ptr(),
            ))
        })();
        libc::posix_spawn_file_actions_destroy(&mut actions);
        libc::posix_spawnattr_destroy(&mut attributes);
        spawned?;
    }
    Ok(Child {
        pid,
        session,
        status: None,
        stdin: input.map(|(_, write)| fs::File::from(write)),
        stdout: Some(fs::File::from(stdout.0)),
        stderr: Some(fs::File::from(stderr.0)),
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn spawn_child(command: &Command, stdin: bool, session: bool) -> io::Result<Child> {
    use std::os::fd::OwnedFd;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child_command = Command::new(command.get_program());
    child_command.args(command.get_args()).env_clear();
    for (name, value) in command.get_envs() {
        if let Some(value) = value {
            child_command.env(name, value);
        }
    }
    if let Some(cwd) = command.get_current_dir() {
        child_command.current_dir(cwd);
    }
    if session {
        unsafe {
            child_command.pre_exec(|| rustix::process::setsid().map(drop).map_err(io::Error::from));
        }
    }
    let mut child = child_command
        .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(Child {
        pid: child.id() as libc::pid_t,
        session,
        status: None,
        stdin: child
            .stdin
            .take()
            .map(|pipe| fs::File::from(OwnedFd::from(pipe))),
        stdout: child
            .stdout
            .take()
            .map(|pipe| fs::File::from(OwnedFd::from(pipe))),
        stderr: child
            .stderr
            .take()
            .map(|pipe| fs::File::from(OwnedFd::from(pipe))),
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn confined(program: &Path) -> io::Result<Command> {
    let boundary = codex_omd_sandbox::container_boundary();
    if !boundary {
        codex_omd_sandbox::probe().map_err(|error| {
            io::Error::other(error.replacen("sandbox_unavailable", "runner_sandbox_unavailable", 1))
        })?;
    }
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/");
    if boundary {
        command.env(codex_omd_sandbox::BOUNDARY_ENV, "container");
    }
    if let Some(abi) = std::env::var_os("OMD_SANDBOX_ABI") {
        command.env("OMD_SANDBOX_ABI", abi);
    }
    Ok(command)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn confined(program: &Path) -> io::Result<Command> {
    if !cfg!(target_os = "macos") {
        return Err(io::Error::other(
            "unsupported_platform: mods require macOS Seatbelt or Linux Landlock",
        ));
    }
    let literal = serde_json::to_string(program)?;
    let profile = format!(
        "(version 1)(deny default)(allow process-exec (literal {literal}))(allow process-info* (target self))(allow sysctl-read)(allow signal (target self))(allow file-read* (literal \"/\")(literal {literal})(subpath \"/System/Library\")(subpath \"/usr/lib\")(literal \"/dev/null\")(literal \"/dev/urandom\")(literal \"/dev/random\"))(allow file-write* (literal \"/dev/null\"))"
    );
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .args(["-p", &profile])
        .arg(program)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/");
    Ok(command)
}

/// Starts the mod runner confined, with pipes for its standard streams.
pub(crate) fn spawn_runner(program: &Path) -> io::Result<Child> {
    spawn_child(&confined(program)?, true, false)
}

#[cfg(target_os = "macos")]
pub(crate) fn footprint(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is a writable `rusage_info_v4`, the size `RUSAGE_INFO_V4` asks for.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        )
    };
    // SAFETY: a zero status filled `info`.
    (status == 0).then(|| unsafe { info.assume_init() }.ri_lifetime_max_phys_footprint)
}

/// Lifetime peak resident memory minus file-backed pages, the closest match to macOS's peak physical footprint.
#[cfg(target_os = "linux")]
pub(crate) fn footprint(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? << 10)
    };
    Some(field("VmHWM:")?.saturating_sub(field("RssFile:").unwrap_or(0)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn footprint(_pid: u32) -> Option<u64> {
    None
}

/// Ends a runner by pid; the caller guarantees it isn't reaped yet.
pub(crate) fn terminate(pid: u32) {
    // SAFETY: an unreaped child's pid cannot be reused.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
}

pub(crate) fn exit_signal(status: ExitStatus) -> Option<i32> {
    status.signal()
}

pub(crate) fn printed(bytes: Vec<u8>, _truncated: bool) -> Vec<u8> {
    bytes
}

pub(crate) fn spawn_refused(_error: &io::Error) -> Option<String> {
    None
}

pub fn launch_refused(_code: Option<i32>, _stderr: &str) -> Option<String> {
    None
}

/// Writes all of `bytes`, or fails with `TimedOut` once the reader is behind and `going` says no.
pub(crate) fn write_while(
    pipe: &mut Pipe,
    mut bytes: &[u8],
    going: &dyn Fn() -> bool,
) -> io::Result<()> {
    use rustix::event::PollFd;
    use rustix::event::PollFlags;
    use rustix::event::Timespec;
    use rustix::fs::OFlags;
    let flags = rustix::fs::fcntl_getfl(&*pipe)?;
    if !flags.contains(OFlags::NONBLOCK) {
        rustix::fs::fcntl_setfl(&*pipe, flags | OFlags::NONBLOCK)?;
    }
    let pause = Timespec {
        tv_sec: 0,
        tv_nsec: 10_000_000,
    };
    while !bytes.is_empty() {
        match io::Write::write(pipe, bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !going() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match rustix::event::poll(&mut [PollFd::new(&*pipe, PollFlags::OUT)], Some(&pause))
                {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Ends reads that wait on a pipe some other process still holds open.
pub(crate) struct Interrupt {
    pub(crate) shutdown: UnixStream,
    wake: Arc<UnixStream>,
}

impl Interrupt {
    pub(crate) fn new() -> io::Result<Self> {
        let (wake, shutdown) = UnixStream::pair()?;
        Ok(Self {
            shutdown,
            wake: Arc::new(wake),
        })
    }

    /// Reads `pipe` until it closes or the interrupt fires, then at most `remaining` bytes already in it.
    pub(crate) fn reader<R>(&self, pipe: R, remaining: usize) -> RunnerPipe<R> {
        RunnerPipe {
            pipe,
            shutdown: self.wake.clone(),
            remaining_after_shutdown: remaining,
        }
    }

    pub(crate) fn fire(&self) {
        let _ = self.shutdown.shutdown(std::net::Shutdown::Write);
    }

    /// Waits for a thread whose reads this interrupt ended.
    pub(crate) fn join<T>(&self, reader: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
        reader.join()
    }
}

pub(crate) struct RunnerPipe<R> {
    pipe: R,
    shutdown: Arc<UnixStream>,
    remaining_after_shutdown: usize,
}

impl<R: AsFd + Read> Read for RunnerPipe<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use rustix::event::{PollFd, PollFlags, poll};
        let mut fds = [
            PollFd::new(&self.pipe, PollFlags::IN),
            PollFd::new(&*self.shutdown, PollFlags::IN),
        ];
        loop {
            match poll(&mut fds, None) {
                Err(rustix::io::Errno::INTR) => continue,
                result => {
                    result?;
                    break;
                }
            }
        }
        if fds[1].revents().is_empty() {
            return self.pipe.read(buf);
        }
        if self.remaining_after_shutdown == 0 || fds[0].revents().is_empty() {
            return Ok(0);
        }
        let limit = buf.len().min(self.remaining_after_shutdown);
        let count = self.pipe.read(&mut buf[..limit])?;
        self.remaining_after_shutdown -= count;
        Ok(count)
    }
}
