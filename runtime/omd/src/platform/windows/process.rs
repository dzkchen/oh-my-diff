use super::check;
use super::folders::terminated_path;
use super::names::startable;
use std::ffi::OsStr;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::io::Read;
use std::mem::size_of;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::ptr::null;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::Foundation::ERROR_OPERATION_ABORTED;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT;
use windows_sys::Win32::Foundation::SetHandleInformation;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
use windows_sys::Win32::System::JobObjects::JobObjectExtendedLimitInformation;
use windows_sys::Win32::System::JobObjects::SetInformationJobObject;
use windows_sys::Win32::System::JobObjects::TerminateJobObject;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::ProcessStatus::K32GetProcessMemoryInfo;
use windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
use windows_sys::Win32::System::Threading::CreateProcessW;
use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
use windows_sys::Win32::System::Threading::DeleteProcThreadAttributeList;
use windows_sys::Win32::System::Threading::EXTENDED_STARTUPINFO_PRESENT;
use windows_sys::Win32::System::Threading::GetExitCodeProcess;
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::System::Threading::InitializeProcThreadAttributeList;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_JOB_LIST;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
use windows_sys::Win32::System::Threading::STARTF_USESTDHANDLES;
use windows_sys::Win32::System::Threading::STARTUPINFOEXW;
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::System::Threading::UpdateProcThreadAttribute;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

mod container;
use container::Confinement;
pub(crate) use container::spawn_runner;

const PIPE_BYTES: u32 = 64 << 10;
const KILLED: u32 = 1;
const KILL_WAIT_MS: u32 = 10_000;

/// A started program; it and everything it starts share a job that ends with this value or with the host.
pub(crate) struct Child {
    process: OwnedHandle,
    job: OwnedHandle,
    pid: u32,
    status: Option<ExitStatus>,
    pub(crate) stdin: Option<fs::File>,
    pub(crate) stdout: Option<fs::File>,
    pub(crate) stderr: Option<fs::File>,
}

impl Child {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.wait_for(0)
    }

    fn wait_for(&mut self, milliseconds: u32) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            let process = self.process.as_raw_handle();
            // SAFETY: `process` is open and the exit code is writable.
            unsafe {
                match WaitForSingleObject(process, milliseconds) {
                    WAIT_OBJECT_0 => {
                        let mut code = 0;
                        check(GetExitCodeProcess(process, &mut code))?;
                        self.status = Some(ExitStatus::from_raw(code));
                    }
                    WAIT_TIMEOUT => {}
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        }
        Ok(self.status)
    }

    pub(crate) fn kill(&mut self) {
        self.kill_tree();
        let _ = self.wait_for(KILL_WAIT_MS);
    }

    /// Ends the program and everything it started.
    pub(crate) fn kill_tree(&self) {
        // SAFETY: the job handle is open.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), KILLED) };
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait_for(INFINITE).map(Option::unwrap_or_default)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill();
    }
}

struct Attributes {
    storage: Vec<usize>,
}

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only asks for the size; the second gets aligned storage of that size.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            let mut storage = vec![0_usize; size.div_ceil(size_of::<usize>()).max(1)];
            check(InitializeProcThreadAttributeList(
                storage.as_mut_ptr().cast(),
                count,
                0,
                &mut size,
            ))?;
            Ok(Self { storage })
        }
    }

    /// Adds one attribute; `value` must stay in place until the process has started.
    fn set<T: ?Sized>(&mut self, name: u32, value: &T) -> io::Result<()> {
        // SAFETY: the list is initialized and `value` covers the size passed with it.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.storage.as_mut_ptr().cast(),
                0,
                name as usize,
                std::ptr::from_ref(value).cast::<c_void>(),
                size_of_val(value),
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialized and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.storage.as_mut_ptr().cast()) };
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: success returns two new handles, owned here.
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), PIPE_BYTES))?;
        Ok((
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        ))
    }
}

fn job(
    configure: impl FnOnce(&mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION),
) -> io::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE as JOB_OBJECT_LIMIT;
    configure(&mut limits);
    // SAFETY: success returns a new handle, owned here; the limits are passed with their size.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        Ok(job)
    }
}

/// Quotes one argument the way the C runtime and Rust split a command line.
fn quote(argument: &OsStr, line: &mut Vec<u16>) -> io::Result<()> {
    let units = argument.encode_wide().collect::<Vec<_>>();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !line.is_empty() {
        line.push(u16::from(b' '));
    }
    let special = [b' ', b'\t', b'\n', 0x0b, b'"'].map(u16::from);
    if !units.is_empty() && !units.iter().any(|unit| special.contains(unit)) {
        line.extend(units);
        return Ok(());
    }
    let (slash, mark) = (u16::from(b'\\'), u16::from(b'"'));
    line.push(mark);
    let mut slashes = 0;
    for unit in units {
        if unit == slash {
            slashes += 1;
        } else {
            if unit == mark {
                line.extend(std::iter::repeat_n(slash, slashes + 1));
            }
            slashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(slash, slashes));
    line.push(mark);
    Ok(())
}

fn environment(command: &Command) -> io::Result<Vec<u16>> {
    let mut block = Vec::new();
    for (name, value) in command.get_envs() {
        let Some(value) = value else { continue };
        let (name, value) = (
            name.encode_wide().collect::<Vec<_>>(),
            value.encode_wide().collect::<Vec<_>>(),
        );
        if name.is_empty()
            || name[1..].contains(&u16::from(b'='))
            || name.contains(&0)
            || value.contains(&0)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        block.extend(name);
        block.push(u16::from(b'='));
        block.extend(value);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Starts `command` with only its standard streams and in its own job; its environment must already be cleared and set in full.
pub(crate) fn spawn_child(command: &Command, stdin: bool, _session: bool) -> io::Result<Child> {
    startable(Path::new(command.get_program())).map_err(io::Error::other)?;
    start(command, stdin, None)
}

fn start(command: &Command, stdin: bool, confinement: Option<&Confinement>) -> io::Result<Child> {
    static INHERITING: Mutex<()> = Mutex::new(());
    let program = Path::new(command.get_program());
    if !program.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let application = terminated_path(program)?;
    let mut line = Vec::new();
    quote(program.as_os_str(), &mut line)?;
    for argument in command.get_args() {
        quote(argument, &mut line)?;
    }
    line.push(0);
    let block = environment(command)?;
    let folder = command.get_current_dir().map(terminated_path).transpose()?;

    let (input, writer) = if stdin {
        let (read, write) = pipe()?;
        (read, Some(fs::File::from(write)))
    } else {
        (fs::File::open("NUL")?.into(), None)
    };
    let (stdout, output) = pipe()?;
    let (stderr, errors) = pipe()?;
    let ends = [&input, &output, &errors].map(AsRawHandle::as_raw_handle);
    let job = job(|limits| {
        if confinement.is_some() {
            Confinement::limit(limits);
        }
    })?;
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::new(8)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &ends)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    if let Some(confinement) = confinement {
        confinement.set(&mut attributes)?;
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = ends;
    startup.lpAttributeList = attributes.storage.as_mut_ptr().cast();
    let security = confinement.map(Confinement::security);
    let security = security.as_ref().map_or(null(), std::ptr::from_ref);
    let console = if confinement.is_some() {
        DETACHED_PROCESS
    } else {
        CREATE_NO_WINDOW
    };
    let mut process = PROCESS_INFORMATION::default();
    {
        let _inheriting = INHERITING.lock().unwrap_or_else(PoisonError::into_inner);
        for end in ends {
            // SAFETY: the handle is open.
            check(unsafe { SetHandleInformation(end, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
        }
        // SAFETY: every string ends in a NUL, and everything the attributes point at outlives the call.
        let started = check(unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                security,
                security,
                1,
                console | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                folder.as_ref().map_or(null(), Vec::as_ptr),
                (&raw const startup).cast(),
                &mut process,
            )
        });
        drop((input, output, errors));
        started?;
    }
    // SAFETY: success returned two new handles, owned here.
    let process_handle = unsafe {
        drop(OwnedHandle::from_raw_handle(process.hThread));
        OwnedHandle::from_raw_handle(process.hProcess)
    };
    Ok(Child {
        process: process_handle,
        job,
        pid: process.dwProcessId,
        status: None,
        stdin: writer,
        stdout: Some(stdout.into()),
        stderr: Some(stderr.into()),
    })
}

fn open_process(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: success returns a new handle, owned here.
    unsafe {
        let process: HANDLE = OpenProcess(access, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(process))
    }
}

/// Peak private memory; a process that exists but can't be measured counts as over any limit.
pub(crate) fn footprint(pid: u32) -> Option<u64> {
    let process = match open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return None,
        Err(_) => return Some(u64::MAX),
        Ok(process) => process,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: the structure is writable and passed with its size.
    let known = unsafe {
        K32GetProcessMemoryInfo(
            process.as_raw_handle(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    } != 0;
    Some(if known {
        counters.PeakPagefileUsage as u64
    } else {
        u64::MAX
    })
}

/// Ends a runner by pid; the caller guarantees it isn't reaped yet.
pub(crate) fn terminate(pid: u32) {
    if let Ok(process) = open_process(pid, PROCESS_TERMINATE) {
        // SAFETY: the handle is open.
        unsafe { TerminateProcess(process.as_raw_handle(), KILLED) };
    }
}

pub(crate) fn exit_signal(_status: ExitStatus) -> Option<i32> {
    None
}

/// Ends reads that wait on a pipe some other process still holds open.
pub(crate) struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self(Arc::default()))
    }

    /// Reads `pipe` until it closes or the interrupt fires, then at most `remaining` bytes already in it.
    pub(crate) fn reader<R>(&self, pipe: R, remaining: usize) -> RunnerPipe<R> {
        RunnerPipe {
            pipe,
            stopped: self.0.clone(),
            remaining,
        }
    }

    pub(crate) fn fire(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Waits for a thread whose reads this interrupt ended.
    pub(crate) fn join<T>(&self, reader: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
        while !reader.is_finished() {
            // SAFETY: the thread handle stays open until the join below.
            unsafe { CancelSynchronousIo(reader.as_raw_handle()) };
            std::thread::sleep(Duration::from_millis(1));
        }
        reader.join()
    }
}

pub(crate) struct RunnerPipe<R> {
    pipe: R,
    stopped: Arc<AtomicBool>,
    remaining: usize,
}

impl<R: AsRawHandle + Read> RunnerPipe<R> {
    fn waiting(&self) -> usize {
        let mut available = 0;
        // SAFETY: the pipe is open and the count is writable.
        let known = unsafe {
            PeekNamedPipe(
                self.pipe.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } != 0;
        if known { available as usize } else { 0 }
    }
}

impl<R: AsRawHandle + Read> Read for RunnerPipe<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let stopped = self.stopped.load(Ordering::Acquire);
            let limit = if stopped {
                buffer.len().min(self.remaining).min(self.waiting())
            } else {
                buffer.len()
            };
            if limit == 0 {
                return Ok(0);
            }
            match self.pipe.read(&mut buffer[..limit]) {
                Err(error) if error.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {}
                result => {
                    let count = result?;
                    if stopped {
                        self.remaining -= count;
                    }
                    return Ok(count);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "process/tests.rs"]
mod tests;
