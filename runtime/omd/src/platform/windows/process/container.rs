use super::Attributes;
use super::Child;
use super::start;
use crate::platform::windows::access::Descriptor;
use crate::platform::windows::access::reclaim;
use crate::platform::windows::access::sid_text;
use crate::platform::windows::access::token;
use crate::platform::windows::access::token_information;
use crate::platform::windows::check;
use crate::platform::windows::folders::home;
use crate::platform::windows::folders::shell_path;
use crate::platform::windows::folders::windows_folder;
use crate::platform::windows::names::startable;
use crate::platform::windows::names::terminated;
use std::fs;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DISABLED_BY_POLICY;
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::Foundation::ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION;
use windows_sys::Win32::Foundation::WAIT_ABANDONED;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Security::CreateRestrictedToken;
use windows_sys::Win32::Security::CreateWellKnownSid;
use windows_sys::Win32::Security::DISABLE_MAX_PRIVILEGE;
use windows_sys::Win32::Security::FreeSid;
use windows_sys::Win32::Security::Isolation::CreateAppContainerProfile;
use windows_sys::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows_sys::Win32::Security::Isolation::GetAppContainerFolderPath;
use windows_sys::Win32::Security::PSID;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
use windows_sys::Win32::Security::SECURITY_MAX_SID_SIZE;
use windows_sys::Win32::Security::SID_AND_ATTRIBUTES;
use windows_sys::Win32::Security::TOKEN_APPCONTAINER_INFORMATION;
use windows_sys::Win32::Security::TOKEN_ASSIGN_PRIMARY;
use windows_sys::Win32::Security::TOKEN_DUPLICATE;
use windows_sys::Win32::Security::TOKEN_GROUPS;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TokenAppContainerSid;
use windows_sys::Win32::Security::TokenCapabilities;
use windows_sys::Win32::Security::TokenIsAppContainer;
use windows_sys::Win32::Security::TokenRestrictedSids;
use windows_sys::Win32::Security::TokenSecurityAttributes;
use windows_sys::Win32::Security::WRITE_RESTRICTED;
use windows_sys::Win32::Security::WinNullSid;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Registry::RegDeleteTreeW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES;
use windows_sys::Win32::System::Threading::ReleaseMutex;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

const PACKAGE: &str = "ohmydiff.runner";
const STORAGE: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Storage\ohmydiff.runner";
const LOW_PRIVILEGE: &str = "WIN://NOALLAPPPKG";
const ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;
const MEMORY_BACKSTOP: usize = 1 << 30;
const TURN_WAIT_MS: u32 = 10_000;
/// Strict handles, no win32k, no extension points, control-flow guard, no other fonts, and images only from this machine, unlabelled and from System32 first.
const MITIGATIONS: u64 =
    1 << 24 | 1 << 28 | 1 << 32 | 1 << 40 | 1 << 48 | 1 << 52 | 1 << 56 | 1 << 60;

/// The one low-privilege app container every runner starts in; it has no capability and no folder of its own.
pub(super) struct Container {
    sid: PSID,
}

// SAFETY: the SID is plain memory that nothing changes after it is derived.
unsafe impl Send for Container {}
// SAFETY: as above.
unsafe impl Sync for Container {}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the SID came from the derive call and is freed once.
        unsafe { FreeSid(self.sid) };
    }
}

pub(super) struct Confinement {
    pub(super) capabilities: SECURITY_CAPABILITIES,
    pub(super) opted_out: u32,
    no_children: u32,
    mitigations: u64,
    descriptor: Descriptor,
    pub(super) token: Option<OwnedHandle>,
}

impl Confinement {
    pub(super) fn set(&self, attributes: &mut Attributes) -> io::Result<()> {
        attributes.set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            &self.capabilities,
        )?;
        attributes.set(
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            &self.opted_out,
        )?;
        attributes.set(
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
            &self.no_children,
        )?;
        attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &self.mitigations)
    }

    pub(super) fn limit(limits: &mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION) {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = MEMORY_BACKSTOP;
    }

    /// Keeps runners, which share one package, from opening each other.
    pub(super) fn security(&self) -> SECURITY_ATTRIBUTES {
        self.descriptor.attributes()
    }
}

impl Container {
    fn derive() -> io::Result<Self> {
        let name = terminated(PACKAGE)?;
        let mut sid = null_mut();
        // SAFETY: the name ends in a NUL and success fills `sid`.
        let result = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        if result != 0 || sid.is_null() {
            return Err(unavailable(format!(
                "the package id failed with {result:#010x}"
            )));
        }
        Ok(Self { sid })
    }

    /// Creates the package on first use and takes away the storage Windows gives it.
    pub(super) fn prepared() -> io::Result<Self> {
        if !super::counts_shared_memory() {
            return Err(unavailable(
                "this version of Windows doesn't report shared memory; install its updates"
                    .to_owned(),
            ));
        }
        let container = Self::derive()?;
        let _turn = Turn::take()?;
        if !container.folder().is_ok_and(|folder| folder.is_dir()) {
            container.create()?;
        }
        container.close_storage()?;
        Ok(container)
    }

    /// Makes the package again after something deleted it.
    fn repair(&self) -> io::Result<()> {
        let _turn = Turn::take()?;
        self.create()?;
        self.close_storage()
    }

    fn create(&self) -> io::Result<()> {
        let name = terminated(PACKAGE)?;
        let title = terminated("Oh My Diff mod runner")?;
        let mut sid = null_mut();
        // SAFETY: the strings end in a NUL; a returned SID is freed here.
        let result = unsafe {
            let result = CreateAppContainerProfile(
                name.as_ptr(),
                title.as_ptr(),
                title.as_ptr(),
                null(),
                0,
                &mut sid,
            );
            if !sid.is_null() {
                FreeSid(sid);
            }
            result
        };
        if result == 0 || result == ALREADY_EXISTS {
            Ok(())
        } else {
            Err(unavailable(format!(
                "the package profile failed with {result:#010x}"
            )))
        }
    }

    fn folder(&self) -> io::Result<PathBuf> {
        let sid = terminated(sid_text(self.sid)?)?;
        let mut path = null_mut();
        // SAFETY: the SID text ends in a NUL and success fills `path`.
        let result = unsafe { GetAppContainerFolderPath(sid.as_ptr(), &mut path) };
        if result != 0 || path.is_null() {
            return Err(unavailable(format!(
                "the package folder failed with {result:#010x}"
            )));
        }
        Ok(shell_path(path))
    }

    /// Takes away the folder and the registry key Windows gives a package, which would outlive its runners.
    fn close_storage(&self) -> io::Result<()> {
        let folder = self.folder()?;
        let package = folder
            .parent()
            .filter(|package| package.file_name().is_some_and(|name| name == PACKAGE))
            .unwrap_or(&folder);
        let open = |place: std::path::Display<'_>, error: io::Error| {
            unavailable(format!("{place} stays open to mods: {error}"))
        };
        close(package).map_err(|error| open(package.display(), error))?;
        let key = terminated(STORAGE)?;
        // SAFETY: the name ends in a NUL.
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) } {
            0 | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(open(
                Path::new(STORAGE).display(),
                io::Error::from_raw_os_error(code as i32),
            )),
        }
    }

    pub(super) fn confinement(&self) -> io::Result<Confinement> {
        Ok(Confinement {
            capabilities: SECURITY_CAPABILITIES {
                AppContainerSid: self.sid,
                Capabilities: null_mut(),
                CapabilityCount: 0,
                Reserved: 0,
            },
            opted_out: 1,
            no_children: 1,
            mitigations: MITIGATIONS,
            descriptor: Descriptor::private("", "GA")?,
            token: Some(write_restricted()?),
        })
    }

    /// Reads the started program's own token, so a launch that lost its confinement never gets a byte of mod code.
    pub(super) fn check(&self, child: &Child) -> io::Result<()> {
        let failed =
            |error: io::Error| unavailable(format!("the runner's token can't be read: {error}"));
        let token = token(child.tree.process.as_raw_handle()).map_err(failed)?;
        let flag = token_information(&token, TokenIsAppContainer).map_err(failed)?;
        if flag.first().is_none_or(|flag| *flag as u32 != 1) {
            return Err(unavailable("the runner has no app container".to_owned()));
        }
        let package = token_information(&token, TokenAppContainerSid).map_err(failed)?;
        // SAFETY: the class fills this structure, whose SID lies in the same buffer.
        let package = unsafe {
            (*package.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer
        };
        if package.is_null() || sid_text(package)? != sid_text(self.sid)? {
            return Err(unavailable("the runner is in another package".to_owned()));
        }
        let capabilities = token_information(&token, TokenCapabilities).map_err(failed)?;
        // SAFETY: the class fills this structure.
        if unsafe { (*capabilities.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount } != 0 {
            return Err(unavailable("the runner has a capability".to_owned()));
        }
        let restricting = token_information(&token, TokenRestrictedSids).map_err(failed)?;
        // SAFETY: the class fills this structure.
        if unsafe { (*restricting.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount } != 1 {
            return Err(unavailable(
                "the runner can write where every app may".to_owned(),
            ));
        }
        let mark = LOW_PRIVILEGE
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let marked = token_information(&token, TokenSecurityAttributes)
            .map_err(failed)?
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<_>>()
            .windows(mark.len())
            .any(|window| window == mark);
        if marked {
            Ok(())
        } else {
            Err(unavailable(
                "the runner can reach what every app may read".to_owned(),
            ))
        }
    }
}

/// Holds back other hosts of this user while this one creates or closes the package, which Windows can't do twice at once.
struct Turn(OwnedHandle);

impl Turn {
    fn take() -> io::Result<Self> {
        let name = terminated(format!(r"Local\{PACKAGE}"))?;
        let failed = |reason: String| unavailable(format!("the package is busy: {reason}"));
        // SAFETY: the name ends in a NUL; success returns a new handle, owned here.
        unsafe {
            let mutex = CreateMutexW(null(), 0, name.as_ptr());
            if mutex.is_null() {
                return Err(failed(io::Error::last_os_error().to_string()));
            }
            let mutex = OwnedHandle::from_raw_handle(mutex);
            match WaitForSingleObject(mutex.as_raw_handle(), TURN_WAIT_MS) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(mutex)),
                _ => Err(failed("another host holds it".to_owned())),
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: this thread took the mutex and still holds it.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

/// The user's own token, except that it can write only what nobody is granted; Windows leaves a few places writable to every container.
fn write_restricted() -> io::Result<OwnedHandle> {
    let mut nobody = [0_u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut size = SECURITY_MAX_SID_SIZE;
    let (mut own, mut restricted) = (null_mut(), null_mut());
    // SAFETY: the buffer holds any SID, and each success returns a new handle, owned here.
    unsafe {
        check(CreateWellKnownSid(
            WinNullSid,
            null_mut(),
            nobody.as_mut_ptr().cast(),
            &mut size,
        ))?;
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
            &mut own,
        ))?;
        let own = OwnedHandle::from_raw_handle(own);
        let nobody = SID_AND_ATTRIBUTES {
            Sid: nobody.as_mut_ptr().cast(),
            Attributes: 0,
        };
        check(CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED,
            0,
            null(),
            0,
            null(),
            1,
            &nobody,
            &mut restricted,
        ))?;
        Ok(OwnedHandle::from_raw_handle(restricted))
    }
}

/// Leaves a folder and all it holds to the user, outermost first so that no mod can swap an entry meanwhile.
fn close(folder: &Path) -> io::Result<()> {
    reclaim(folder, true)?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(io::Error::other("a link is in it"));
        }
        if kind.is_dir() {
            close(&entry.path())?;
        } else {
            reclaim(&entry.path(), false)?;
        }
    }
    Ok(())
}

fn unavailable(reason: String) -> io::Error {
    io::Error::other(format!("runner_sandbox_unavailable: {reason}"))
}

pub(super) fn runner_command(program: &Path) -> io::Result<Command> {
    let windows = windows_folder()?;
    let home =
        home().ok_or_else(|| unavailable("the user's home folder can't be resolved".to_owned()))?;
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("LOCALAPPDATA", home.join(r"AppData\Local"))
        .env("SystemRoot", &windows)
        .current_dir(windows.join("System32"));
    Ok(command)
}

/// Starts the mod runner in its container, or not at all.
pub(crate) fn spawn_runner(program: &Path) -> io::Result<Child> {
    confined(&runner_command(program)?)
}

static CONTAINER: Mutex<Option<Arc<Container>>> = Mutex::new(None);

pub(super) fn container() -> io::Result<Arc<Container>> {
    let mut prepared = CONTAINER.lock().unwrap_or_else(PoisonError::into_inner);
    match &*prepared {
        Some(container) => Ok(container.clone()),
        None => Ok(prepared.insert(Arc::new(Container::prepared()?)).clone()),
    }
}

pub(super) fn confined(command: &Command) -> io::Result<Child> {
    let container = container()?;
    let confinement = container
        .confinement()
        .map_err(|error| unavailable(format!("the container can't be set up: {error}")))?;
    match container.launch(command, Some(&confinement)) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && Path::new(command.get_program()).is_file() =>
        {
            container.repair()?;
            container.launch(command, Some(&confinement))
        }
        result => result,
    }
    .map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => unavailable(format!("the start failed: {error}")),
        _ => error,
    })
}

impl Container {
    /// Starts `command` and hands it over only once its own token proves the container.
    pub(super) fn launch(
        &self,
        command: &Command,
        confinement: Option<&Confinement>,
    ) -> io::Result<Child> {
        let program = Path::new(command.get_program());
        startable(program).map_err(unavailable)?;
        let mut child = start(command, true, true, confinement).map_err(|error| {
            match error.raw_os_error().unwrap_or_default() as u32 {
                ERROR_FILE_NOT_FOUND => error,
                code @ (ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION
                | ERROR_ACCESS_DISABLED_BY_POLICY) => unavailable(format!(
                    "a policy on this computer blocks {} (error {code}); its administrator must allow it",
                    program.display()
                )),
                ERROR_ACCESS_DENIED => unavailable(
                    "Windows refused the container (error 5), as it does inside another restricted sandbox"
                        .to_owned(),
                ),
                _ => unavailable(format!("the start failed: {error}")),
            }
        })?;
        if let Err(error) = self.check(&child) {
            child.kill();
            return Err(error);
        }
        Ok(child)
    }
}
