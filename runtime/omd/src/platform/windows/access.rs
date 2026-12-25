use super::check;
use super::files::SHARE_ALL;
use super::files::regular;
use super::names::terminated;
use super::names::verbatim;
use crate::platform::FileStatus;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::ptr::null;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::ACL;
use windows_sys::Win32::Security::ACL_REVISION;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::Authorization::GetSecurityInfo;
use windows_sys::Win32::Security::Authorization::SDDL_REVISION_1;
use windows_sys::Win32::Security::Authorization::SE_FILE_OBJECT;
use windows_sys::Win32::Security::Authorization::SetNamedSecurityInfoW;
use windows_sys::Win32::Security::Authorization::SetSecurityInfo;
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::GetSecurityDescriptorControl;
use windows_sys::Win32::Security::GetSecurityDescriptorDacl;
use windows_sys::Win32::Security::GetTokenInformation;
use windows_sys::Win32::Security::InitializeAcl;
use windows_sys::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;
use windows_sys::Win32::Security::PSID;
use windows_sys::Win32::Security::SE_DACL_PROTECTED;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TOKEN_USER;
use windows_sys::Win32::Security::TokenUser;
use windows_sys::Win32::Security::UNPROTECTED_DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::CREATE_NEW;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_APPEND_DATA;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA;
use windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS;
use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;

/// The rights a written file is opened with: its bytes, its own access list, and its replacement or removal.
pub(super) const WRITE_ACCESS: u32 =
    GENERIC_READ | GENERIC_WRITE | DELETE | READ_CONTROL | WRITE_DAC;

/// A security descriptor the system allocated.
pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the pointer came from LocalAlloc and is freed once.
        unsafe { LocalFree(self.0) };
    }
}

impl Descriptor {
    /// Grants `right` to the user and the system, and nothing to anyone else, whatever the parent folder grants.
    pub(super) fn private(flags: &str, right: &str) -> io::Result<Self> {
        let user = user_sid()?;
        let text = terminated(format!(
            "O:{user}D:P(A;{flags};{right};;;SY)(A;{flags};{right};;;{user})"
        ))?;
        let mut descriptor = null_mut();
        // SAFETY: the text ends in a NUL and success fills `descriptor`.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }

    pub(super) fn file() -> io::Result<Self> {
        Self::private("", "FA")
    }

    pub(super) fn folder() -> io::Result<Self> {
        Self::private("OICI", "FA")
    }

    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    pub(super) fn pointer(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    pub(super) fn of(file: &fs::File) -> io::Result<Self> {
        let mut descriptor = null_mut();
        // SAFETY: `file` is open with READ_CONTROL and success fills `descriptor`.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        coded(status)?;
        Ok(Self(descriptor))
    }

    fn list(&self) -> io::Result<*const ACL> {
        let (mut present, mut defaulted, mut list) = (0, 0, null_mut());
        // SAFETY: the descriptor is valid; the list stays inside it.
        check(unsafe {
            GetSecurityDescriptorDacl(self.0, &mut present, &mut list, &mut defaulted)
        })?;
        if present == 0 || list.is_null() {
            return Err(io::Error::other("file_access_unprotected"));
        }
        Ok(list)
    }

    fn protected(&self) -> io::Result<bool> {
        let (mut control, mut revision) = (0, 0);
        // SAFETY: the descriptor is valid and both results are writable.
        check(unsafe { GetSecurityDescriptorControl(self.0, &mut control, &mut revision) })?;
        Ok(control & SE_DACL_PROTECTED != 0)
    }
}

fn coded(status: u32) -> io::Result<()> {
    match status {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Copies a string the system allocated with LocalAlloc and frees it.
fn local_text(text: *mut u16) -> String {
    let mut length = 0;
    // SAFETY: `text` ends in a NUL and is freed once, after the copy.
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        copy
    }
}

pub(super) fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the caller passes a valid SID and success fills `text`.
    check(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    Ok(local_text(text))
}

pub(super) fn token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: success returns a new handle, owned here.
    unsafe {
        check(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// One class of token information, in pointer-aligned storage.
pub(super) fn token_information(token: &OwnedHandle, class: i32) -> io::Result<Vec<usize>> {
    let mut length = 0;
    // SAFETY: the first call only asks for the size; the second gets a buffer of at least that size.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut length);
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0_usize; (length as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        ))?;
        Ok(buffer)
    }
}

pub(super) fn user_sid() -> io::Result<&'static str> {
    static USER: OnceLock<String> = OnceLock::new();
    if let Some(user) = USER.get() {
        return Ok(user);
    }
    // SAFETY: the pseudo handle is always valid.
    let user = token_information(&token(unsafe { GetCurrentProcess() })?, TokenUser)?;
    // SAFETY: TokenUser fills a TOKEN_USER whose SID lies in the same buffer.
    let text = sid_text(unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid })?;
    Ok(USER.get_or_init(|| text))
}

fn open_with(path: &Path, access: u32, disposition: u32) -> io::Result<fs::File> {
    let path = [verbatim(path)?, vec![0]].concat();
    let descriptor = Descriptor::file()?;
    let attributes = descriptor.attributes();
    // SAFETY: the path ends in a NUL, and the attributes outlive the call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            SHARE_ALL,
            &attributes,
            disposition,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call returned a new handle, owned here.
    regular(unsafe { fs::File::from_raw_handle(handle) })
}

/// Opens or creates a private lock file, refusing a link.
pub(crate) fn open_lock(path: &Path) -> io::Result<fs::File> {
    open_with(path, GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS)
}

pub(crate) fn append_private(path: &Path) -> io::Result<fs::File> {
    open_with(
        path,
        FILE_GENERIC_WRITE & !FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_READ_ATTRIBUTES,
        OPEN_ALWAYS,
    )
}

pub(crate) fn create_private(path: &Path) -> io::Result<fs::File> {
    open_with(path, WRITE_ACCESS, CREATE_NEW)
}

pub(crate) fn private_tempfile(prefix: &str, parent: &Path) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(prefix)
        .make_in(parent, create_private)
}

pub(crate) fn private_tempdir(prefix: &str, parent: &Path) -> io::Result<tempfile::TempDir> {
    let directory = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    make_private(directory.path())?;
    Ok(directory)
}

pub(crate) fn private_dir(path: &Path, recursive: bool) -> io::Result<()> {
    let name = [verbatim(path)?, vec![0]].concat();
    let descriptor = Descriptor::folder()?;
    let create = || {
        // SAFETY: the path ends in a NUL, and the descriptor outlives the call.
        check(unsafe { CreateDirectoryW(name.as_ptr(), &descriptor.attributes()) })
    };
    if !recursive {
        return create();
    }
    match create() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            private_dir(path.parent().ok_or(error)?, true)?;
            match create() {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {
                    Ok(())
                }
                result => result,
            }
        }
        Err(_) if path.is_dir() => Ok(()),
        result => result,
    }
}

/// Limits an existing file or folder, not what a link names, to the user and the system.
pub(crate) fn make_private(path: &Path) -> io::Result<()> {
    let file = fs::OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let descriptor = if FileStatus::of(&file)?.is_dir() {
        Descriptor::folder()?
    } else {
        Descriptor::file()?
    };
    set_list(&file, descriptor.list()?, true)
}

/// Like `make_private`, for an entry whose list leaves its owner no right but to change it. `path` must not be a link.
pub(super) fn reclaim(path: &Path, folder: bool) -> io::Result<()> {
    let name = [verbatim(path)?, vec![0]].concat();
    let descriptor = if folder {
        Descriptor::folder()?
    } else {
        Descriptor::file()?
    };
    // SAFETY: the path ends in a NUL and the list belongs to `descriptor`, which outlives the call.
    coded(unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            descriptor.list()?,
            null(),
        )
    })
}

fn set_list(file: &fs::File, list: *const ACL, protected: bool) -> io::Result<()> {
    let inheritance = if protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    // SAFETY: `file` is open with WRITE_DAC and `list` is a valid ACL for the whole call.
    coded(unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | inheritance,
            null_mut(),
            null_mut(),
            list,
            null(),
        )
    })
}

/// The permissions a rewritten file keeps: its access list and read-only attribute, or its folder's when new.
#[derive(Clone)]
pub(crate) struct Access {
    list: Option<std::sync::Arc<Descriptor>>,
    read_only: bool,
}

// SAFETY: the descriptor is plain memory that nothing changes after it is read.
unsafe impl Send for Descriptor {}
// SAFETY: as above.
unsafe impl Sync for Descriptor {}

impl Access {
    pub(crate) fn of(file: &fs::File) -> io::Result<Self> {
        Ok(Self {
            list: Some(std::sync::Arc::new(Descriptor::of(file)?)),
            read_only: FileStatus::of(file)?.mode & FILE_ATTRIBUTE_READONLY != 0,
        })
    }

    pub(crate) fn new_file(_executable: bool) -> Self {
        Self {
            list: None,
            read_only: false,
        }
    }

    pub(crate) fn apply(&self, file: &fs::File) -> io::Result<()> {
        if let Some(descriptor) = &self.list {
            set_list(file, descriptor.list()?, descriptor.protected()?)?;
        } else {
            let mut empty = ACL::default();
            // SAFETY: the buffer is one ACL header, the size passed with it.
            check(unsafe {
                InitializeAcl(
                    (&raw mut empty).cast::<ACL>(),
                    size_of::<ACL>() as u32,
                    ACL_REVISION,
                )
            })?;
            set_list(file, &empty, false)?;
        }
        if self.read_only {
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(true);
            file.set_permissions(permissions)?;
        }
        Ok(())
    }
}
