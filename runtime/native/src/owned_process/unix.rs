use codex_utils_pty::process_group::kill_process_group;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Child;
use std::process::ChildStderr;
use std::process::ChildStdin;
use std::process::ChildStdout;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

/// Ends or waits for a started program from any thread.
#[derive(Clone)]
pub(crate) struct Group {
    leader: u32,
    /// Set under the lock that reaps the child, so nothing signals a pid the system may have reused.
    reaped: Arc<Mutex<bool>>,
}

impl Group {
    pub(crate) fn kill_if_alive(&self) {
        let reaped = self.reaped.lock().unwrap_or_else(PoisonError::into_inner);
        if !*reaped {
            let _ = kill_process_group(self.leader);
        }
    }

    pub(crate) fn reaped(&self) -> bool {
        *self.reaped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until the leader has exited, without reaping it; fails once something else has.
    pub(crate) fn wait_for_exit(&self) -> io::Result<()> {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.leader,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            } == 0
            {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

pub(crate) struct OwnedProcess {
    child: Child,
    group: Group,
    pub(crate) stdin: Option<ChildStdin>,
    pub(crate) stdout: Option<ChildStdout>,
    pub(crate) stderr: Option<ChildStderr>,
}

impl OwnedProcess {
    pub(crate) fn spawn(mut command: Command, stdin: bool, stderr: bool) -> io::Result<Self> {
        let piped = |wanted| {
            if wanted {
                Stdio::piped()
            } else {
                Stdio::null()
            }
        };
        let mut child = command
            .stdin(piped(stdin))
            .stdout(Stdio::piped())
            .stderr(piped(stderr))
            .process_group(0)
            .spawn()?;
        Ok(Self {
            group: Group {
                leader: child.id(),
                reaped: Arc::new(Mutex::new(false)),
            },
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
        })
    }

    pub(crate) fn group(&self) -> Group {
        self.group.clone()
    }

    /// Leaves an exited leader unreaped, so its group id stays reserved until `end` kills the group.
    pub(crate) fn exited(&self) -> io::Result<bool> {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                self.child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { info.si_pid() } != 0)
    }

    pub(crate) fn end(&mut self) {
        let mut reaped = self
            .group
            .reaped
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !*reaped {
            let _ = kill_process_group(self.child.id());
            let _ = self.child.kill();
            let _ = self.child.wait();
            *reaped = true;
        }
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.end();
    }
}
