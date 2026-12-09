use super::Result;
use super::code_cache::CacheRoot;
use super::code_cache::CodeCache;
use super::failure;
use crate::host::Child;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

/// The runner installed beside the host executable, as release artifacts and cargo targets lay them out.
pub(super) fn runner_path() -> Result<PathBuf> {
    let host = std::env::current_exe()?.canonicalize()?;
    let runner = host.with_file_name("omd-runner");
    match runner.canonicalize() {
        Ok(runner) if runner.is_file() => Ok(runner),
        _ => Err(failure(format!(
            "runner_unavailable: {} is missing; reinstall Oh My Diff",
            runner.display()
        ))),
    }
}

#[cfg(target_os = "linux")]
fn sandboxed(program: &Path) -> Result<Command> {
    let boundary = codex_omd_sandbox::container_boundary();
    if !boundary {
        codex_omd_sandbox::probe().map_err(|error| {
            failure(error.replacen("sandbox_unavailable", "runner_sandbox_unavailable", 1))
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
fn sandboxed(program: &Path) -> Result<Command> {
    if !cfg!(target_os = "macos") {
        return Err(failure(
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

type Spares = (Vec<Child>, Option<Instant>);

static SPARES: Mutex<Spares> = Mutex::new((Vec::new(), None));
static REFILLING: AtomicBool = AtomicBool::new(false);
static SPARE_EPOCH: AtomicU64 = AtomicU64::new(0);
const RESULT_LINE_BYTES: usize = 1_048_576;
const BUSY_RUNNERS: usize = 3;
const IDLE_AFTER: Duration = Duration::from_secs(5);

/// Stops a runner, reporting whether the memory watchdog had already killed it.
fn stop(mut child: Child) -> bool {
    let exceeded = untrack(child.id());
    child.kill();
    let _ = child.wait();
    exceeded
}

const MEMORY_LIMIT: u64 = 512 << 20;
const MEMORY_POLL: Duration = Duration::from_millis(50);
/// Live runner pids `(exceeded, reaped)`; signals and reaps both happen under this lock, so a reused pid is never killed.
static TRACKED: Mutex<BTreeMap<u32, (bool, bool)>> = Mutex::new(BTreeMap::new());
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static WATCHDOG: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();

/// Runners execute mod code only inside a conversation, so the watchdog polls only while one is open.
struct InFlight;

impl InFlight {
    fn enter() -> Self {
        if IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::AcqRel) == 0
            && let Some(watchdog) = WATCHDOG.get()
        {
            watchdog.unpark();
        }
        Self
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn untrack(pid: u32) -> bool {
    TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&pid)
        .is_some_and(|(exceeded, _)| exceeded)
}

/// `try_wait` under the watchdog's lock: whether the runner has exited (or cannot be polled).
fn exited(child: &mut Child) -> bool {
    let mut tracked = TRACKED.lock().unwrap_or_else(PoisonError::into_inner);
    let exited = !matches!(child.try_wait(), Ok(None));
    if exited && let Some((_, reaped)) = tracked.get_mut(&child.id()) {
        *reaped = true;
    }
    exited
}

fn memory_failure() -> std::io::Error {
    failure(format!(
        "mod_out_of_memory: the mod's runner exceeded {} MiB of memory",
        MEMORY_LIMIT >> 20
    ))
}

#[cfg(target_os = "macos")]
fn footprint(pid: u32) -> Option<u64> {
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
fn footprint(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? << 10)
    };
    Some(field("VmHWM:")?.saturating_sub(field("RssFile:").unwrap_or(0)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn footprint(_pid: u32) -> Option<u64> {
    None
}

/// Checked on every reply because a callback can allocate and answer between two watchdog polls.
fn overran(child: &Child) -> bool {
    footprint(child.id()).is_some_and(|bytes| bytes > MEMORY_LIMIT)
}

/// The V8 heap flag does not bound ArrayBuffers, so one shared thread kills any runner whose peak physical footprint passes `MEMORY_LIMIT`.
fn track(child: &Child) {
    TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(child.id(), (false, false));
    WATCHDOG.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                if IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) == 0 {
                    std::thread::park();
                    continue;
                }
                std::thread::sleep(MEMORY_POLL);
                let mut tracked = TRACKED.lock().unwrap_or_else(PoisonError::into_inner);
                for (pid, (exceeded, _)) in tracked
                    .iter_mut()
                    .filter(|(_, (exceeded, reaped))| !*exceeded && !*reaped)
                {
                    if footprint(*pid).is_some_and(|bytes| bytes > MEMORY_LIMIT) {
                        // SAFETY: an unreaped child's pid cannot be reused, and reaping waits for this lock.
                        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
                        *exceeded = true;
                    }
                }
            }
        })
        .thread()
        .clone()
    });
}

/// Trims spares after five idle seconds and releases all spares and unpinned stateless runners after a minute.
fn reap() {
    static REAPER: std::sync::Once = std::sync::Once::new();
    REAPER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                for runner in retire_warm(|runner| {
                    !runner.session && runner.pinned.is_none() && runner.used.elapsed() >= WARM_IDLE
                }) {
                    runner.stop();
                }
                let surplus = {
                    let Ok(mut spares) = SPARES.lock() else {
                        return;
                    };
                    if spares.1.is_some_and(|last| last.elapsed() >= IDLE_AFTER)
                        && !spares.0.is_empty()
                    {
                        let kept =
                            usize::from(spares.1.is_some_and(|last| last.elapsed() < WARM_IDLE));
                        spares.0.split_off(kept)
                    } else {
                        Vec::new()
                    }
                };
                for child in surplus {
                    stop(child);
                }
            }
        });
    });
}

fn spawn() -> Result<Child> {
    let runner = runner_path()?;
    let child = crate::host::spawn_child(&sandboxed(&runner)?, true, false)?;
    track(&child);
    Ok(child)
}

fn runner(event: &Value) -> Result<Child> {
    let (warm, wanted, missing) = {
        let mut spares = SPARES.lock().map_err(|_| failure("mod_runner_poisoned"))?;
        let busy = spares.1.is_some_and(|last| last.elapsed() < IDLE_AFTER);
        spares.1 = Some(Instant::now());
        for child in spares.0.extract_if(.., exited) {
            stop(child);
        }
        let warm = (!spares.0.is_empty()).then(|| spares.0.remove(0));
        let wanted = match (event == "inspect", busy) {
            (true, _) => 0,
            (false, true) => BUSY_RUNNERS,
            (false, false) => 1,
        };
        (warm, wanted, wanted.saturating_sub(spares.0.len()))
    };
    reap();
    if missing > 0 && !REFILLING.swap(true, Ordering::AcqRel) {
        let epoch = SPARE_EPOCH.load(Ordering::Acquire);
        let refill = std::thread::Builder::new().spawn(move || {
            for _ in 0..missing {
                if SPARE_EPOCH.load(Ordering::Acquire) != epoch {
                    break;
                }
                let Ok(child) = spawn() else {
                    break;
                };
                let mut spares = SPARES.lock().unwrap_or_else(PoisonError::into_inner);
                if spares.0.len() < wanted && SPARE_EPOCH.load(Ordering::Acquire) == epoch {
                    spares.0.push(child);
                } else {
                    drop(spares);
                    stop(child);
                    break;
                }
            }
            REFILLING.store(false, Ordering::Release);
        });
        if refill.is_err() {
            REFILLING.store(false, Ordering::Release);
        }
    }
    warm.map_or_else(spawn, Ok)
}

pub(super) const INPUT_LIMIT: usize = 4_194_304;

pub(super) fn request_line(request: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(request)?;
    if bytes.len() > INPUT_LIMIT {
        return Err(failure("input_limit"));
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Package-identity fields a reused runner keeps, so matching requests omit them and stay under the pipe buffer.
pub(super) const KEPT_FIELDS: [&str; 4] = ["source", "assets", "surface", "field_policies"];

pub(super) trait Kept {
    fn kept_digest(&self) -> Result<[u8; 32]>;
    fn kept_line(&self) -> Result<Vec<u8>>;
}

impl Kept for Value {
    fn kept_digest(&self) -> Result<[u8; 32]> {
        kept_digest(self)
    }

    fn kept_line(&self) -> Result<Vec<u8>> {
        kept_line(self)
    }
}

pub(super) fn kept_digest<R>(request: &R) -> Result<[u8; 32]>
where
    R: for<'a> std::ops::Index<&'a str, Output = Value>,
{
    use sha2::Digest;
    let mut digest = sha2::Sha256::new();
    for field in KEPT_FIELDS {
        digest.update(serde_json::to_vec(&request[field])?);
        digest.update([0]);
    }
    Ok(digest.finalize().into())
}

pub(super) fn kept_line(request: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut line = serde_json::to_value(request)?;
    if let Some(fields) = line.as_object_mut() {
        for field in KEPT_FIELDS {
            fields.remove(field);
        }
        fields.insert("kept".into(), serde_json::json!(KEPT_FIELDS));
    }
    request_line(&line)
}

const DIAGNOSTIC_BYTES: usize = 769;

struct RunnerPipe<R> {
    pipe: R,
    shutdown: Arc<UnixStream>,
    remaining_after_shutdown: usize,
}

impl<R: AsFd + Read> Read for RunnerPipe<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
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

struct RunnerOutput {
    shutdown: UnixStream,
    lines: mpsc::Receiver<Vec<u8>>,
    reader: std::thread::JoinHandle<()>,
    errors: std::thread::JoinHandle<Vec<u8>>,
}

impl RunnerOutput {
    fn new(stdout: File, stderr: File, wake: UnixStream, shutdown: UnixStream) -> Self {
        let wake = Arc::new(wake);
        let (lines, reader) = lines(RunnerPipe {
            pipe: stdout,
            shutdown: wake.clone(),
            remaining_after_shutdown: 0,
        });
        let errors = std::thread::spawn(move || {
            let mut pipe = RunnerPipe {
                pipe: stderr,
                shutdown: wake,
                remaining_after_shutdown: DIAGNOSTIC_BYTES,
            };
            let mut output = Vec::new();
            let mut chunk = [0; 1024];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => output
                        .extend_from_slice(&chunk[..count.min(DIAGNOSTIC_BYTES - output.len())]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            output
        });
        Self {
            shutdown,
            lines,
            reader,
            errors,
        }
    }

    fn finish(self) -> Vec<u8> {
        let _ = self.shutdown.shutdown(std::net::Shutdown::Write);
        let _ = self.reader.join();
        self.errors.join().unwrap_or_default()
    }
}

fn start_runner(event: &Value) -> Result<(Child, File, RunnerOutput)> {
    let (wake, shutdown) = UnixStream::pair()?;
    let mut child = runner(event)?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        stop(child);
        return Err(failure("missing_runner_pipe"));
    };
    Ok((
        child,
        stdin,
        RunnerOutput::new(stdout, stderr, wake, shutdown),
    ))
}

fn lines(
    stdout: impl Read + Send + 'static,
) -> (mpsc::Receiver<Vec<u8>>, std::thread::JoinHandle<()>) {
    let (sender, lines) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match (&mut stdout)
                .take(RESULT_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    (lines, reader)
}

/// How long a fresh runner may take to report ready; its callback budget starts then.
const RUNNER_START: Duration = Duration::from_secs(10);

#[allow(clippy::too_many_arguments)]
fn converse(
    stdin: &mut File,
    lines: &mpsc::Receiver<Vec<u8>>,
    bytes: &[u8],
    cache: Option<&CodeCache>,
    fresh: bool,
    budget: Duration,
    active: &dyn Fn() -> bool,
    host: &mut dyn FnMut(Value) -> Result<Value>,
) -> (Result<Option<Value>>, Instant) {
    let _in_flight = InFlight::enter();
    let budgeted = || Instant::now() + budget + Duration::from_millis(250);
    let mut deadline = if fresh {
        Instant::now() + RUNNER_START
    } else {
        budgeted()
    };
    if let Err(error) = stdin.write_all(bytes) {
        return (Err(error), deadline);
    }
    let output = loop {
        if !active() {
            break Err(failure("callback_cancelled"));
        }
        let line = match lines.recv_timeout(Duration::from_millis(10)) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => break Err(failure("callback_timeout")),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(None),
        };
        if line.len() > RESULT_LINE_BYTES {
            break Err(failure("output_limit"));
        }
        let frame = match serde_json::from_slice::<Value>(&line) {
            Ok(frame) if frame.get("call").is_some() || frame.get("call_batch").is_some() => frame,
            Ok(frame) if frame == serde_json::json!({"ready": true}) => {
                deadline = budgeted();
                continue;
            }
            Ok(frame) if frame.get("code_cache").is_some() => {
                if let Some(cache) = cache {
                    cache.keep(&frame["code_cache"]);
                }
                continue;
            }
            Ok(frame) => break Ok(Some(frame)),
            Err(_) => break Ok(None),
        };
        let started = Instant::now();
        let receipt = match host(frame) {
            Ok(receipt) => receipt,
            Err(error) => break Err(error),
        };
        deadline += started.elapsed();
        let mut receipt = receipt.to_string().into_bytes();
        receipt.push(b'\n');
        if let Err(error) = stdin.write_all(&receipt) {
            break Err(error);
        }
    };
    (output, deadline)
}

struct Warm {
    key: String,
    child: Child,
    stdin: File,
    output: RunnerOutput,
    used: Instant,
    serve: bool,
    session: bool,
    /// A mounted component's runner and its owner (`""` for the terminal, else the client): never idle-retired or evicted, only unmounted or retired by a newer package identity.
    pinned: Option<String>,
    born: Instant,
    /// Bytes of the activation request outside its serve fields.
    base: usize,
    /// Digest of the `KEPT_FIELDS` a reused runner holds.
    kept: Option<[u8; 32]>,
}

impl Warm {
    fn stop(self) -> Vec<u8> {
        self.halt().0
    }

    fn halt(self) -> (Vec<u8>, bool) {
        if let Some(owner) = &self.pinned
            && let Ok(mut mounted) = MOUNTED.lock()
        {
            mounted.remove(&(owner.clone(), self.key.clone()));
        }
        let exceeded = stop(self.child);
        (self.output.finish(), exceeded)
    }

    /// Stops a failed runner; a watchdog kill outranks the failure it caused.
    fn fail(self, error: Option<std::io::Error>) -> std::io::Error {
        match self.halt() {
            (_, true) => memory_failure(),
            (errors, false) => error.unwrap_or_else(|| process_failure(&errors)),
        }
    }
}

pub(crate) fn release_disposable_runners() {
    for runner in retire_warm(|runner| !runner.session && runner.pinned.is_none()) {
        runner.stop();
    }
    let spares = {
        let mut spares = SPARES.lock().unwrap_or_else(PoisonError::into_inner);
        SPARE_EPOCH.fetch_add(1, Ordering::AcqRel);
        std::mem::take(&mut spares.0)
    };
    for child in spares {
        stop(child);
    }
}

/// Stops every pooled and spare runner, so the next callback starts as at launch.
pub(super) fn stop_runners() {
    SESSION_BINDINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    SESSION_KEYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    for runner in retire_warm(|_| true) {
        runner.stop();
    }
    let spares = {
        let mut spares = SPARES.lock().unwrap_or_else(PoisonError::into_inner);
        SPARE_EPOCH.fetch_add(1, Ordering::AcqRel);
        std::mem::take(&mut spares.0)
    };
    for child in spares {
        stop(child);
    }
}

/// Live runners other than idle spares, and the sum of their peak physical footprints.
pub(super) fn runner_usage() -> (usize, u64) {
    let spares: Vec<u32> = SPARES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .0
        .iter()
        .map(Child::id)
        .collect();
    let tracked = TRACKED.lock().unwrap_or_else(PoisonError::into_inner);
    let live: Vec<u32> = tracked
        .iter()
        .filter(|(pid, (_, reaped))| !*reaped && !spares.contains(pid))
        .map(|(pid, _)| *pid)
        .collect();
    (live.len(), live.into_iter().filter_map(footprint).sum())
}

static SESSION_BINDINGS: Mutex<BTreeMap<String, (String, String)>> = Mutex::new(BTreeMap::new());

pub(super) fn session_key(owner: &str, thread: &str, binding: &str) -> Result<String> {
    static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let scope = format!("{owner}:{thread}");
    let mut bindings = SESSION_BINDINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((previous, key)) = bindings.get(&scope)
        && previous == binding
    {
        return Ok(key.clone());
    }
    if bindings.len() >= 32 && !bindings.contains_key(&scope) {
        return Err(failure("session_activation_limit"));
    }
    if let Some((_, key)) = bindings.remove(&scope) {
        invalidate_warm(&key);
    }
    let epoch = EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = format!("runner:session:{scope}:{epoch}");
    bindings.insert(scope, (binding.to_owned(), key.clone()));
    Ok(key)
}

pub(super) fn invalidate_session_owner(owner: &str, thread: Option<&str>) {
    let scope = format!("{owner}:");
    let mut bindings = SESSION_BINDINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let keys = bindings
        .extract_if(.., |key, _| {
            key.starts_with(&scope)
                && thread.is_none_or(|thread| *key == format!("{scope}{thread}"))
        })
        .map(|(_, (_, key))| key)
        .collect::<Vec<_>>();
    for key in keys {
        invalidate_warm(&key);
    }
}

pub(super) fn session_current(key: &str) -> bool {
    SESSION_BINDINGS
        .lock()
        .is_ok_and(|bindings| bindings.values().any(|(_, current)| current == key))
}

pub(super) fn invalidate_activation(key: &str) {
    SESSION_BINDINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|_, (_, current)| current != key);
    invalidate_warm(key);
}

pub(super) fn invalidate_warm(key: &str) {
    SESSION_KEYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(key);
    for runner in retire_warm(|runner| runner.key == key) {
        runner.stop();
    }
}

/// Unmounts that a runner mid-step outside the pool must honour when it returns: owner, key part, time.
static UNMOUNTED: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

fn retire_pinned(owner: &str, part: String) {
    if let Ok(mut unmounted) = UNMOUNTED.lock() {
        unmounted.retain(|(.., at)| at.elapsed() < WARM_IDLE);
        unmounted.push((owner.to_owned(), part.clone(), Instant::now()));
    }
    let mut retired =
        retire_warm(|runner| runner.pinned.as_deref() == Some(owner) && runner.key.contains(&part));
    if retired.is_empty() {
        return;
    }
    if let Ok(mut mounted) = MOUNTED.lock() {
        for runner in &mut retired {
            if let Some(by) = runner.pinned.take() {
                mounted.remove(&(by, runner.key.clone()));
            }
        }
    }
    // Callers hold view and instance locks; the runners are already out of the pool and the mount count.
    std::thread::spawn(move || {
        for runner in retired {
            runner.stop();
        }
    });
}

pub(super) fn unmount(owner: &str, id: &str, component: &str) {
    retire_pinned(owner, format!(":component:{id}:{component}:"));
}

pub(super) fn detach(client: &str) {
    retire_pinned(client, ":component:".to_owned());
}

static WARM: Mutex<Vec<Warm>> = Mutex::new(Vec::new());
/// Every live pinned runner, pooled or mid-step, by owner and key: the cap on a mount.
static MOUNTED: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());
/// Pinned keys with a step running, so a second step of one instance waits instead of spawning a runner.
static STEPPING: (Mutex<BTreeSet<String>>, Condvar) = (Mutex::new(BTreeSet::new()), Condvar::new());
const WARM_RUNNERS: usize = 4;
const PINNED_RUNNERS: usize = 4;
const REUSED_RUNNERS: usize = 2;
const MAX_POOLED_RUNNERS: usize = 16;
static POOL_SIZES: Mutex<BTreeMap<u64, PoolSize>> = Mutex::new(BTreeMap::new());
const WARM_IDLE: Duration = Duration::from_secs(60);

#[cfg(test)]
static TEST_POOLS: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn exclusive_pools() -> std::sync::MutexGuard<'static, ()> {
    TEST_POOLS.lock().unwrap_or_else(PoisonError::into_inner)
}

static PENDING_INSPECTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) struct InspectedRunner(Option<Box<Warm>>);

impl InspectedRunner {
    fn hold(runner: Warm) -> Option<Self> {
        use std::sync::atomic::Ordering::Relaxed;
        if PENDING_INSPECTIONS
            .try_update(Relaxed, Relaxed, |n| {
                (n < MAX_POOLED_RUNNERS).then_some(n + 1)
            })
            .is_err()
        {
            runner.stop();
            return None;
        }
        Some(Self(Some(Box::new(runner))))
    }

    pub(super) fn publish(mut self) {
        if let Some(runner) = self.0.take() {
            pool(*runner);
        }
    }
}

impl Drop for InspectedRunner {
    fn drop(&mut self) {
        if let Some(runner) = self.0.take() {
            runner.stop();
        }
        PENDING_INSPECTIONS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) enum Retention<'a> {
    Callback(&'a dyn Fn(&Value) -> bool),
    Inspection(&'a mut Option<InspectedRunner>),
}

static SESSION_KEYS: Mutex<std::collections::BTreeSet<String>> =
    Mutex::new(std::collections::BTreeSet::new());

pub(super) struct Stepping(Option<String>);

impl Stepping {
    pub(super) fn enter_guarded(key: &str, active: &dyn Fn() -> bool) -> Result<Self> {
        let (stepping, freed) = &STEPPING;
        let mut stepping = stepping.lock().unwrap_or_else(PoisonError::into_inner);
        let started = Instant::now();
        while stepping.contains(key) {
            if !active() {
                return Err(failure("callback_cancelled"));
            }
            if started.elapsed() >= Duration::from_secs(5) {
                return Err(failure("callback_execution_budget"));
            }
            stepping = freed
                .wait_timeout(stepping, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if !active() {
            return Err(failure("callback_cancelled"));
        }
        stepping.insert(key.to_owned());
        Ok(Self(Some(key.to_owned())))
    }

    pub(super) fn enter(key: &str, pinned: bool) -> Self {
        if !pinned {
            return Self(None);
        }
        let (stepping, freed) = &STEPPING;
        let mut stepping = stepping.lock().unwrap_or_else(PoisonError::into_inner);
        while stepping.contains(key) {
            stepping = freed.wait(stepping).unwrap_or_else(PoisonError::into_inner);
        }
        stepping.insert(key.to_owned());
        Self(Some(key.to_owned()))
    }
}

impl Drop for Stepping {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            let (stepping, freed) = &STEPPING;
            stepping
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            freed.notify_all();
        }
    }
}

/// Registers a new pinned runner, refusing a fifth for its owner and retiring the owner's runner of the same instance under an older package identity.
fn mount(owner: &str, key: &str) -> Result<()> {
    let instance = key.rsplit_once(':').map_or(key, |(instance, _)| instance);
    for stale in retire_warm(|runner| {
        runner.pinned.as_deref() == Some(owner)
            && runner.key != key
            && runner.key.rsplit_once(':').map(|(prefix, _)| prefix) == Some(instance)
    }) {
        stale.stop();
    }
    let mut mounted = MOUNTED
        .lock()
        .map_err(|_| failure("mod_runtime_poisoned"))?;
    if mounted.iter().filter(|(by, _)| by == owner).count() >= PINNED_RUNNERS {
        return Err(failure(format!(
            "component_limit: at most {PINNED_RUNNERS} modules stay mounted at once for the terminal or one client"
        )));
    }
    mounted.insert((owner.to_owned(), key.to_owned()));
    Ok(())
}

fn warm_runner(key: &str, serve: bool, event: &Value) -> Result<Warm> {
    let (child, stdin, output) = start_runner(event)?;
    Ok(Warm {
        key: key.to_owned(),
        child,
        stdin,
        output,
        used: Instant::now(),
        serve,
        session: false,
        pinned: None,
        born: Instant::now(),
        base: 0,
        kept: None,
    })
}

/// Warm render runners are reused for the same `key` (package, settings and state, everything except the render's own input); other callbacks reuse a runner only of the same package identity, each in a fresh context.
pub(super) fn evaluate_warm<R>(
    key: &str,
    request: &R,
    cache_root: Option<&CacheRoot>,
    budget: Duration,
    active: &dyn Fn() -> bool,
    retention: Retention<'_>,
    host: &mut dyn FnMut(Value) -> Result<Value>,
) -> Result<Value>
where
    R: serde::Serialize + Kept + for<'a> std::ops::Index<&'a str, Output = Value>,
{
    let kept = (request["reuse"] == true)
        .then(|| request.kept_digest())
        .transpose()?;
    let serve = || {
        request_line(
            &[
                "event",
                "activation_id",
                "name",
                "payload",
                "receipts",
                "state",
                "ui_state",
                "virtual_time_ms",
                "registrations_sha256",
            ]
            .map(|field| (field, &request[field]))
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>(),
        )
    };
    let _stepping = Stepping::enter(key, request["event"] == "component");
    if request["session_activation"] == true {
        let mut keys = SESSION_KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        if !keys.contains(key) && keys.len() >= 32 {
            return Err(failure("session_activation_limit"));
        }
        keys.insert(key.to_owned());
    }
    let mut reused = WARM.lock().ok().and_then(|mut runners| {
        let index = runners.iter().position(|runner| runner.key == key)?;
        Some(runners.swap_remove(index))
    });
    if let Some(dead) = reused.take_if(|warm| exited(&mut warm.child)) {
        if dead.session {
            dead.halt();
            return Err(failure("session_activation_lost"));
        }
        let stateful = dead.serve || dead.pinned.is_some();
        if dead.halt().1 && stateful {
            return Err(memory_failure());
        }
    }
    let mut cache = None;
    let fresh = reused.is_none();
    let (mut warm, bytes) = match reused {
        Some(warm) if kept.is_some() && warm.kept == kept => match request.kept_line() {
            Ok(line) => (warm, line),
            Err(error) => {
                pool(warm);
                return Err(error);
            }
        },
        Some(warm) => {
            let serve = match if kept.is_some() {
                request_line(request)
            } else {
                serve()
            } {
                Ok(serve) => serve,
                Err(error) => {
                    pool(warm);
                    return Err(error);
                }
            };
            // The activation request differs from this one only in the serve fields.
            if warm.base + serve.len() > INPUT_LIMIT + 1 {
                pool(warm);
                return Err(failure("input_limit"));
            }
            (warm, serve)
        }
        None => {
            let bytes = request_line(request)?;
            let base = if kept.is_some() {
                0
            } else {
                bytes.len().saturating_sub(serve()?.len())
            };
            let pinned = (request["event"] == "component").then(|| {
                request["payload"]["client"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            });
            if let Some(owner) = &pinned {
                mount(owner, key)?;
            }
            let mut warm = match warm_runner(key, request["serve"] == true, &request["event"]) {
                Ok(warm) => warm,
                Err(error) => {
                    if let (Some(owner), Ok(mut mounted)) = (&pinned, MOUNTED.lock()) {
                        mounted.remove(&(owner.clone(), key.to_owned()));
                    }
                    return Err(error);
                }
            };
            warm.session = request["session_activation"] == true;
            warm.pinned = pinned;
            warm.base = base;
            cache = cache_root.and_then(|root| CodeCache::open(root, request));
            (warm, offer(cache.as_ref(), bytes))
        }
    };
    warm.kept = kept;
    let (output, _) = converse(
        &mut warm.stdin,
        &warm.output.lines,
        &bytes,
        cache.as_ref(),
        fresh,
        budget,
        active,
        host,
    );
    let error = match output {
        Ok(Some(_)) if overran(&warm.child) => {
            warm.stop();
            return Err(memory_failure());
        }
        Ok(Some(value)) if value.get("error").is_none() => {
            match retention {
                Retention::Inspection(slot) => *slot = InspectedRunner::hold(warm),
                Retention::Callback(reusable) if reusable(&value) => pool(warm),
                Retention::Callback(_) => {
                    warm.stop();
                }
            }
            return Ok(value);
        }
        Ok(Some(value)) => Some(failure(
            value["error"].as_str().unwrap_or("mod_process_failed"),
        )),
        Ok(None) => None,
        Err(error) => Some(error),
    };
    Err(warm.fail(error))
}

/// Packages in one host that take non-render callbacks and that render.
#[derive(Clone, Copy, Default)]
pub(super) struct PoolSize {
    pub(super) callbacks: usize,
    pub(super) renders: usize,
}

/// Keeps one warm runner per active package for callbacks and one for renders; every host in the process shares the pools, so each fits the host with the most such packages (`None` forgets a host).
pub(super) fn size_pools(host: u64, size: Option<PoolSize>) {
    let mut sizes = POOL_SIZES.lock().unwrap_or_else(PoisonError::into_inner);
    match size {
        Some(size) => sizes.insert(host, size),
        None => sizes.remove(&host),
    };
}

fn pool_size(packages: fn(&PoolSize) -> usize, least: usize) -> usize {
    POOL_SIZES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .map(packages)
        .max()
        .unwrap_or_default()
        .clamp(least, MAX_POOLED_RUNNERS)
}

fn retire_warm(retire: impl FnMut(&mut Warm) -> bool) -> Vec<Warm> {
    WARM.lock()
        .map(|mut runners| runners.extract_if(.., retire).collect())
        .unwrap_or_default()
}

/// Returns a runner to the pool, stopping the least recently used of its kind beyond that kind's size, or stopping it if unmounted while out of the pool.
fn pool(mut runner: Warm) {
    runner.used = Instant::now();
    let kind = (runner.serve, runner.pinned.clone());
    if runner.session {
        let keys = SESSION_KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        if !keys.contains(&runner.key) {
            drop(keys);
            runner.stop();
            return;
        }
        WARM.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(runner);
        return;
    }
    let size = match kind {
        (_, Some(_)) => usize::MAX,
        (true, None) => pool_size(|size| size.renders, WARM_RUNNERS),
        (false, None) => pool_size(|size| size.callbacks, REUSED_RUNNERS),
    };
    let evicted = match WARM.lock() {
        Ok(mut runners) => {
            let unmounted = kind.1.as_ref().is_some_and(|owner| {
                UNMOUNTED.lock().is_ok_and(|unmounted| {
                    unmounted.iter().any(|(by, part, at)| {
                        by == owner && runner.key.contains(part) && runner.born <= *at
                    })
                })
            });
            if unmounted {
                drop(runners);
                runner.stop();
                return;
            }
            runners.push(runner);
            let mut evicted = Vec::new();
            while runners
                .iter()
                .filter(|runner| {
                    !runner.session && (runner.serve, &runner.pinned) == (kind.0, &kind.1)
                })
                .count()
                > size
            {
                let oldest = runners
                    .iter()
                    .enumerate()
                    .filter(|(_, runner)| {
                        !runner.session && (runner.serve, &runner.pinned) == (kind.0, &kind.1)
                    })
                    .min_by_key(|(_, runner)| runner.used)
                    .map_or(0, |(index, _)| index);
                evicted.push(runners.swap_remove(oldest));
            }
            evicted
        }
        Err(_) => vec![runner],
    };
    for runner in evicted {
        runner.stop();
    }
}

/// Puts the cached modules a fresh runner may use on their own line before its request.
fn offer(cache: Option<&CodeCache>, request: Vec<u8>) -> Vec<u8> {
    match cache.and_then(|cache| cache.line(INPUT_LIMIT)) {
        Some(mut line) => {
            line.extend(request);
            line
        }
        None => request,
    }
}

fn process_failure(errors: &[u8]) -> std::io::Error {
    let errors = String::from_utf8_lossy(errors);
    if errors.contains("heap out of memory") || errors.contains("Reached heap limit") {
        failure("mod_out_of_memory: the mod exceeded its 64 MB heap")
    } else {
        failure(format!(
            "mod_process_failed: {}",
            errors.lines().next().unwrap_or_default()
        ))
    }
}

pub(super) fn evaluate<R>(
    request: &R,
    cache: Option<&CacheRoot>,
    budget: Duration,
    active: &dyn Fn() -> bool,
    host: &mut dyn FnMut(Value) -> Result<Value>,
) -> Result<Value>
where
    R: serde::Serialize + for<'a> std::ops::Index<&'a str, Output = Value>,
{
    let cache = cache.and_then(|root| CodeCache::open(root, request));
    let bytes = offer(cache.as_ref(), request_line(request)?);
    let (mut child, mut stdin, pipes) = start_runner(&request["event"])?;
    let (output, deadline) = converse(
        &mut stdin,
        &pipes.lines,
        &bytes,
        cache.as_ref(),
        true,
        budget,
        active,
        host,
    );
    let overran = overran(&child);
    drop(stdin);
    if output.is_ok() {
        while !exited(&mut child) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let exceeded = untrack(child.id());
    child.kill();
    let status = child.wait();
    let errors = pipes.finish();
    if exceeded || overran {
        return Err(memory_failure());
    }
    let output = output?;
    let status = status?;
    let value = output.ok_or_else(|| process_failure(&errors))?;
    if !status.success() || value.get("error").is_some() {
        return Err(failure(
            value["error"].as_str().unwrap_or("mod_process_failed"),
        ));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
