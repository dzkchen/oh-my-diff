use codex_omd::Child;
use codex_omd::Pipe;
use codex_omd::Tree;
use std::io;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

/// Ends or waits for a started program from any thread.
#[derive(Clone)]
pub(crate) struct Group {
    tree: Tree,
    reaped: Arc<AtomicBool>,
}

impl Group {
    pub(crate) fn kill_if_alive(&self) {
        self.tree.kill();
    }

    pub(crate) fn reaped(&self) -> bool {
        self.reaped.load(Ordering::Acquire)
    }

    pub(crate) fn wait_for_exit(&self) -> io::Result<()> {
        self.tree.wait()
    }
}

pub(crate) struct OwnedProcess {
    child: Child,
    group: Group,
    pub(crate) stdin: Option<Pipe>,
    pub(crate) stdout: Option<Pipe>,
    pub(crate) stderr: Option<Pipe>,
}

impl OwnedProcess {
    /// Starts `command`, whose environment must already be cleared and set in full.
    pub(crate) fn spawn(command: Command, stdin: bool, stderr: bool) -> io::Result<Self> {
        let mut child = codex_omd::spawn_owned(&command, stdin, stderr)?;
        Ok(Self {
            group: Group {
                tree: child.tree(),
                reaped: Arc::default(),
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

    pub(crate) fn exited(&self) -> io::Result<bool> {
        self.group.tree.ended()
    }

    pub(crate) fn end(&mut self) {
        self.child.kill();
        self.group.reaped.store(true, Ordering::Release);
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.end();
    }
}
