//! The first program inside a container. It starts the real one with less than the container alone would leave it: no
//! identity that opens the user's desktop, and none of the services Windows offers every app container, such as the one
//! that opens links outside.

use crate::container::command_line;
use crate::desktop::Descriptor;
use crate::desktop::checked;
use crate::desktop::wide;
use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::io::RawHandle;
use std::ptr::null;
use std::ptr::null_mut;
use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT;
use windows_sys::Win32::Foundation::SetHandleInformation;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Security::CreateRestrictedToken;
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::GetTokenInformation;
use windows_sys::Win32::Security::SID_AND_ATTRIBUTES;
use windows_sys::Win32::Security::SetKernelObjectSecurity;
use windows_sys::Win32::Security::TOKEN_ASSIGN_PRIMARY;
use windows_sys::Win32::Security::TOKEN_DUPLICATE;
use windows_sys::Win32::Security::TOKEN_GROUPS;
use windows_sys::Win32::Security::TOKEN_INFORMATION_CLASS;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TokenLogonSid;
use windows_sys::Win32::Security::TokenSecurityAttributes;
use windows_sys::Win32::System::Console::FreeConsole;
use windows_sys::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot;
use windows_sys::Win32::System::Diagnostics::ToolHelp::TH32CS_SNAPTHREAD;
use windows_sys::Win32::System::Diagnostics::ToolHelp::THREADENTRY32;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32First;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32Next;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
use windows_sys::Win32::System::Threading::CreateProcessAsUserW;
use windows_sys::Win32::System::Threading::DeleteProcThreadAttributeList;
use windows_sys::Win32::System::Threading::EXTENDED_STARTUPINFO_PRESENT;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::GetExitCodeProcess;
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::System::Threading::InitializeProcThreadAttributeList;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;
use windows_sys::Win32::System::Threading::OpenThread;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE;
use windows_sys::Win32::System::Threading::ResumeThread;
use windows_sys::Win32::System::Threading::STARTF_USESTDHANDLES;
use windows_sys::Win32::System::Threading::STARTUPINFOEXW;
use windows_sys::Win32::System::Threading::THREAD_WRITE_DAC;
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::System::Threading::UpdateProcThreadAttribute;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

pub(crate) const STAGE: &str = "--stage";
/// `SE_GROUP_USE_FOR_DENY_ONLY`
const DENY_ONLY: u32 = 0x10;
const CONSOLE_HOST: i32 = 49;
const CONSOLE_HOST_MS: u32 = 10_000;
const LOW_PRIVILEGE: &str = "WIN://NOALLAPPPKG";

/// Starts `argv` with the environment entries `settings`, which Windows changed for the container.
pub(crate) fn run(settings: &[(String, String)], argv: &[String]) -> Result<i32, String> {
    // SAFETY: nothing else runs in this process yet.
    unsafe {
        for (name, value) in settings {
            std::env::set_var(name, value);
        }
    }
    let failed = |error: io::Error| {
        codex_omd_sandbox::spawn_refused(&error)
            .unwrap_or_else(|| format!("sandbox_launch_failed: {error}"))
    };
    close_to_others().map_err(failed)?;
    let own_console = leave_console().map_err(failed)?;
    let program = start(argv, own_console).map_err(|error| {
        codex_omd_sandbox::spawn_refused(&error)
            .unwrap_or_else(|| format!("sandbox_launch_failed: {}: {error}", argv[0]))
    })?;
    let mut code = 0;
    // SAFETY: the handle is open.
    unsafe {
        WaitForSingleObject(program.as_raw_handle(), INFINITE);
        checked(GetExitCodeProcess(program.as_raw_handle(), &mut code))
            .map_err(|error| format!("sandbox_wait_failed: {error}"))?;
    }
    Ok(code as i32)
}

/// The program runs as the same user and package, so by default it could open this process and use what it still has.
fn close_to_others() -> io::Result<()> {
    let nobody = Descriptor::new("D:P(A;;RC;;;OW)")?;
    let close = |object: HANDLE| {
        // SAFETY: the object is open and the descriptor outlives the call.
        checked(unsafe { SetKernelObjectSecurity(object, DACL_SECURITY_INFORMATION, nobody.raw()) })
    };
    // SAFETY: the entry is as large as it says, and every handle is owned here.
    unsafe {
        close(GetCurrentProcess())?;
        let threads = opened(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..std::mem::zeroed()
        };
        let mut found = Thread32First(threads.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == std::process::id() {
                let thread = opened(OpenThread(THREAD_WRITE_DAC, 0, entry.th32ThreadID))?;
                close(thread.as_raw_handle())?;
            }
            found = Thread32Next(threads.as_raw_handle(), &mut entry);
        }
    }
    Ok(())
}

/// A console made for this process has its own host in the container, which has to end before the program could take it
/// over. A terminal's host is outside, where nothing in here can open it.
fn leave_console() -> io::Result<bool> {
    let mut host = 0_usize;
    // SAFETY: the class fills one pointer-sized number, and the handle is owned here.
    unsafe {
        let status = NtQueryInformationProcess(
            GetCurrentProcess(),
            CONSOLE_HOST,
            (&raw mut host).cast(),
            size_of::<usize>() as u32,
            null_mut(),
        );
        if status < 0 {
            return Err(io::Error::other(format!("no console host ({status:#x})")));
        }
        let host = (host & !3) as u32;
        if host == 0 {
            return Ok(true);
        }
        let Ok(host) = opened(OpenProcess(PROCESS_SYNCHRONIZE, 0, host)) else {
            return Ok(false);
        };
        checked(FreeConsole())?;
        if WaitForSingleObject(host.as_raw_handle(), CONSOLE_HOST_MS) != WAIT_OBJECT_0 {
            return Err(io::Error::other("the console host stays"));
        }
    }
    Ok(true)
}

fn start(argv: &[String], own_console: bool) -> io::Result<OwnedHandle> {
    let token = filtered()?;
    let mut streams = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    let named = streams;
    let mut inherited = Vec::new();
    for stream in &mut streams {
        // SAFETY: the call only marks a handle that this process already has.
        let marked =
            unsafe { SetHandleInformation(*stream, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) != 0 };
        if marked && !inherited.contains(stream) {
            inherited.push(*stream);
        }
    }
    let opted_out = 1_u32;
    let mut attributes = Attributes::new(2)?;
    attributes.set(
        PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
        &raw const opted_out,
        size_of::<u32>(),
    )?;
    if !inherited.is_empty() {
        attributes.set(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherited.as_ptr(),
            size_of_val(inherited.as_slice()),
        )?;
    }
    let mut line = wide(&command_line(argv));
    let program = wide(&argv[0]);
    let console = if own_console { CREATE_NO_WINDOW } else { 0 };
    // SAFETY: the strings end in a NUL, and all that the startup data names outlives the call. Both handles are owned here.
    unsafe {
        let mut startup: STARTUPINFOEXW = std::mem::zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        [
            startup.StartupInfo.hStdInput,
            startup.StartupInfo.hStdOutput,
            startup.StartupInfo.hStdError,
        ] = named;
        startup.lpAttributeList = attributes.list();
        let mut started: PROCESS_INFORMATION = std::mem::zeroed();
        checked(CreateProcessAsUserW(
            token.as_raw_handle(),
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            i32::from(!inherited.is_empty()),
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | console,
            null(),
            null(),
            &startup.StartupInfo,
            &mut started,
        ))?;
        let process = OwnedHandle::from_raw_handle(started.hProcess);
        let thread = OwnedHandle::from_raw_handle(started.hThread);
        let ready = check(&process)
            .and_then(|()| checked(i32::from(ResumeThread(thread.as_raw_handle()) != u32::MAX)));
        if let Err(error) = ready {
            TerminateProcess(process.as_raw_handle(), 1);
            return Err(error);
        }
        Ok(process)
    }
}

/// Reads the started program's own token, so one that kept too much never runs.
fn check(process: &OwnedHandle) -> io::Result<()> {
    let token = token(process.as_raw_handle(), TOKEN_QUERY)?;
    let mark = LOW_PRIVILEGE
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let marked = information(&token, TokenSecurityAttributes)?
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect::<Vec<_>>()
        .windows(mark.len())
        .any(|window| window == mark);
    let logon = information(&token, TokenLogonSid)?;
    // SAFETY: the class fills this structure.
    let logon = unsafe { (*logon.as_ptr().cast::<TOKEN_GROUPS>()).Groups[0].Attributes };
    if marked && logon & DENY_ONLY != 0 {
        return Ok(());
    }
    Err(io::Error::other("the program kept too many rights"))
}

fn filtered() -> io::Result<OwnedHandle> {
    let own = token(
        // SAFETY: the call takes nothing and returns a constant.
        unsafe { GetCurrentProcess() },
        TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
    )?;
    let logon = information(&own, TokenLogonSid)?;
    let mut filtered = null_mut();
    // SAFETY: the class fills this structure, whose SID lies in the same buffer; success returns a new handle.
    unsafe {
        let logon = SID_AND_ATTRIBUTES {
            Sid: (*logon.as_ptr().cast::<TOKEN_GROUPS>()).Groups[0].Sid,
            Attributes: 0,
        };
        checked(CreateRestrictedToken(
            own.as_raw_handle(),
            0,
            1,
            &logon,
            0,
            null(),
            0,
            null(),
            &mut filtered,
        ))?;
        Ok(OwnedHandle::from_raw_handle(filtered))
    }
}

fn token(process: RawHandle, access: u32) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: success returns a new handle, owned here.
    unsafe {
        checked(OpenProcessToken(process, access, &mut token))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

fn information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut length = 0;
    // SAFETY: the first call only asks for the length, and the buffer of the second has it.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut length);
        let mut buffer = vec![0_u64; (length as usize).div_ceil(size_of::<u64>()).max(1)];
        checked(GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer.as_slice()) as u32,
            &mut length,
        ))?;
        Ok(buffer)
    }
}

fn opened(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the caller just got this handle and gives it away.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only asks for the size, and the buffer of the second has it.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            let mut attributes = Self(vec![0; size.div_ceil(size_of::<usize>())]);
            checked(InitializeProcThreadAttributeList(
                attributes.list(),
                count,
                0,
                &mut size,
            ))?;
            Ok(attributes)
        }
    }

    fn list(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    /// `value` has to outlive the launch.
    fn set<T>(&mut self, attribute: u32, value: *const T, size: usize) -> io::Result<()> {
        // SAFETY: the list has room for each attribute that is set once.
        checked(unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute as usize,
                value.cast(),
                size,
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialized and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}
