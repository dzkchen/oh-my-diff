use super::check;
use super::names::startable;
use super::names::terminated_path;
use std::ffi::OsStr;
use std::ffi::c_void;
use std::fs;
use std::io;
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
use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT;
use windows_sys::Win32::Foundation::MAX_PATH;
use windows_sys::Win32::Foundation::SetHandleInformation;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
use windows_sys::Win32::System::JobObjects::JobObjectExtendedLimitInformation;
use windows_sys::Win32::System::JobObjects::SetInformationJobObject;
use windows_sys::Win32::System::JobObjects::TerminateJobObject;
use windows_sys::Win32::System::ProcessStatus::K32GetProcessMemoryInfo;
use windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX2;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
use windows_sys::Win32::System::Threading::CreateProcessAsUserW;
use windows_sys::Win32::System::Threading::CreateProcessW;
use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
use windows_sys::Win32::System::Threading::DeleteProcThreadAttributeList;
use windows_sys::Win32::System::Threading::EXTENDED_STARTUPINFO_PRESENT;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::GetExitCodeProcess;
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::System::Threading::InitializeProcThreadAttributeList;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_JOB_LIST;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE;
use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
use windows_sys::Win32::System::Threading::STARTF_USESTDHANDLES;
use windows_sys::Win32::System::Threading::STARTUPINFOEXW;
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::System::Threading::UpdateProcThreadAttribute;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

mod container;
mod pipe;
use container::Confinement;
pub(crate) use container::spawn_runner;
use pipe::Direction;
pub use pipe::Pipe;
use pipe::pipe;
pub(crate) use pipe::write_while;

const KILLED: u32 = 1;
const KILL_WAIT_MS: u32 = 10_000;

/// Ends or waits for a started program from any thread; the program's id can't be reused while this exists.
#[derive(Clone)]
pub struct Tree {
    process: Arc<OwnedHandle>,
    job: Arc<OwnedHandle>,
}

impl Tree {
    /// Ends the program and everything it started.
    pub fn kill(&self) {
        // SAFETY: the job handle is open.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), KILLED) };
    }

    /// Whether the program itself has ended within `milliseconds`.
    fn ended_within(&self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: the process handle is open.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn ended(&self) -> io::Result<bool> {
        self.ended_within(0)
    }

    pub fn wait(&self) -> io::Result<()> {
        self.ended_within(INFINITE).map(drop)
    }
}

/// A started program; it and everything it starts share a job that ends with this value or with the host.
pub struct Child {
    tree: Tree,
    pid: u32,
    status: Option<ExitStatus>,
    pub stdin: Option<Pipe>,
    pub stdout: Option<Pipe>,
    pub stderr: Option<Pipe>,
}

impl Child {
    pub fn tree(&self) -> Tree {
        self.tree.clone()
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.wait_for(0)
    }

    fn wait_for(&mut self, milliseconds: u32) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() && self.tree.ended_within(milliseconds)? {
            let mut code = 0;
            // SAFETY: the process handle is open and the exit code is writable.
            check(unsafe { GetExitCodeProcess(self.tree.process.as_raw_handle(), &mut code) })?;
            self.status = Some(ExitStatus::from_raw(code));
        }
        Ok(self.status)
    }

    pub fn kill(&mut self) {
        self.kill_tree();
        let _ = self.wait_for(KILL_WAIT_MS);
    }

    /// Ends the program and everything it started.
    pub(crate) fn kill_tree(&self) {
        self.tree.kill();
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
    spawn_owned(command, stdin, true)
}

/// `spawn_child` for a program that may have no `stdin`, and no `stderr` either.
pub fn spawn_owned(command: &Command, stdin: bool, stderr: bool) -> io::Result<Child> {
    startable(Path::new(command.get_program())).map_err(io::Error::other)?;
    start(command, stdin, stderr, None)
}

fn start(
    command: &Command,
    stdin: bool,
    stderr: bool,
    confinement: Option<&Confinement>,
) -> io::Result<Child> {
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
    if folder
        .as_ref()
        .is_some_and(|folder| folder.len() > MAX_PATH as usize - 1)
    {
        return Err(io::Error::other(
            "the working folder's path is longer than 258 characters, which Windows doesn't allow",
        ));
    }

    let (input, writer) = if stdin {
        let (write, read) = pipe(Direction::ToProgram)?;
        (read, Some(write))
    } else {
        (fs::File::open("NUL")?.into(), None)
    };
    let (stdout, output) = pipe(Direction::FromProgram)?;
    let (stderr, errors) = if stderr {
        let (read, write) = pipe(Direction::FromProgram)?;
        (Some(read), write)
    } else {
        (None, fs::OpenOptions::new().write(true).open("NUL")?.into())
    };
    let ends = [&input, &output, &errors].map(AsRawHandle::as_raw_handle);
    #[cfg(test)]
    tests::keep_copies([&input, &output, &errors]);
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
        let flags = console | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
        let folder = folder.as_ref().map_or(null(), Vec::as_ptr);
        // SAFETY: every string ends in a NUL, and everything the attributes point at outlives the call.
        let started = check(unsafe {
            match confinement.and_then(|confinement| confinement.token.as_ref()) {
                Some(token) => CreateProcessAsUserW(
                    token.as_raw_handle(),
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    security,
                    security,
                    1,
                    flags,
                    block.as_ptr().cast(),
                    folder,
                    (&raw const startup).cast(),
                    &mut process,
                ),
                None => CreateProcessW(
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    security,
                    security,
                    1,
                    flags,
                    block.as_ptr().cast(),
                    folder,
                    (&raw const startup).cast(),
                    &mut process,
                ),
            }
        });
        drop((input, output, errors));
        started?;
    }
    // SAFETY: success returned two new handles, owned here.
    let handle = unsafe {
        drop(OwnedHandle::from_raw_handle(process.hThread));
        Arc::new(OwnedHandle::from_raw_handle(process.hProcess))
    };
    let mut child = Child {
        tree: Tree {
            process: handle.clone(),
            job: Arc::new(job),
        },
        pid: process.dwProcessId,
        status: None,
        stdin: None,
        stdout: None,
        stderr: None,
    };
    child.stdin = writer.map(|end| Pipe::new(end, &handle)).transpose()?;
    child.stdout = Some(Pipe::new(stdout, &handle)?);
    child.stderr = stderr.map(|end| Pipe::new(end, &handle)).transpose()?;
    Ok(child)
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

/// Whether no process has this id any more; a process that can't be opened still exists.
pub fn process_gone(pid: u32) -> bool {
    match open_process(pid, PROCESS_SYNCHRONIZE) {
        Err(error) => error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32),
        // SAFETY: the process handle is open.
        Ok(process) => unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0 },
    }
}

/// Peak private memory plus the shared memory it has made; a process that exists but can't be measured counts as over any limit.
pub(crate) fn footprint(pid: u32) -> Option<u64> {
    let process = match open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return None,
        Err(_) => return Some(u64::MAX),
        Ok(process) => process,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
    // SAFETY: the structure is writable and passed with its size.
    let known = unsafe {
        K32GetProcessMemoryInfo(
            process.as_raw_handle(),
            (&raw mut counters).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    } != 0;
    Some(if known {
        counters.PeakPagefileUsage as u64 + counters.SharedCommitUsage
    } else {
        u64::MAX
    })
}

/// Whether Windows reports shared memory, which it does since the updates of late 2023; before, the field stays zero.
fn counts_shared_memory() -> bool {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
    // SAFETY: the structure is writable and passed with its size; this process always has private pages in memory.
    let known = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    } != 0;
    known && counters.PrivateWorkingSetSize > 0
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

/// Ends a runner's readers where its pipes can outlive it; here a `Pipe` ends with its program.
pub(crate) struct Interrupt;

impl Interrupt {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub(crate) fn reader(&self, pipe: Pipe, _remaining: usize) -> Pipe {
        pipe
    }

    pub(crate) fn fire(&self) {}

    pub(crate) fn join<T>(&self, reader: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
        reader.join()
    }
}

#[cfg(test)]
#[path = "process/tests.rs"]
mod tests;
