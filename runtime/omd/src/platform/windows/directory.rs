use super::access::Descriptor;
use super::access::WRITE_ACCESS;
use super::check;
use super::files::REPLACE;
use super::files::SHARE_ALL;
use super::files::alias_refused;
use super::files::final_path;
use super::files::joined;
use super::files::link_refused;
use super::files::rename_request;
use super::files::retrying;
use super::names::component_ok;
use super::names::same_text;
use super::names::units;
use super::names::verbatim;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::ptr::null;
use std::ptr::null_mut;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::FILE_CREATE;
use windows_sys::Wdk::Storage::FileSystem::FILE_DIRECTORY_FILE;
use windows_sys::Wdk::Storage::FileSystem::FILE_NON_DIRECTORY_FILE;
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN;
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_FOR_BACKUP_INTENT;
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_REPARSE_POINT;
use windows_sys::Wdk::Storage::FileSystem::FILE_SYNCHRONOUS_IO_NONALERT;
use windows_sys::Wdk::Storage::FileSystem::FileRenameInformationEx;
use windows_sys::Wdk::Storage::FileSystem::NtCreateFile;
use windows_sys::Wdk::Storage::FileSystem::NtSetInformationFile;
use windows_sys::Win32::Foundation::NTSTATUS;
use windows_sys::Win32::Foundation::OBJ_CASE_INSENSITIVE;
use windows_sys::Win32::Foundation::OBJ_DONT_REPARSE;
use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
use windows_sys::Win32::Foundation::STATUS_REPARSE_POINT_ENCOUNTERED;
use windows_sys::Win32::Foundation::UNICODE_STRING;
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_FLAG_DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO_EX;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::FILE_TRAVERSE;
use windows_sys::Win32::Storage::FileSystem::FileDispositionInfo;
use windows_sys::Win32::Storage::FileSystem::FileDispositionInfoEx;
use windows_sys::Win32::Storage::FileSystem::MAXIMUM_REPARSE_DATA_BUFFER_SIZE;
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_SYMLINK;

const FOLDER: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES;

fn status(code: NTSTATUS) -> io::Result<()> {
    if code >= 0 {
        return Ok(());
    }
    if code == STATUS_REPARSE_POINT_ENCOUNTERED {
        return Err(link_refused());
    }
    // SAFETY: the call only maps one code to another.
    Err(io::Error::from_raw_os_error(
        unsafe { RtlNtStatusToDosError(code) } as i32,
    ))
}

/// An open folder reached without following a link; every name below it is opened the same way.
/// The path the system reports for each opened file must be the one asked for, so another name for a file is refused too.
pub(crate) struct Directory {
    handle: fs::File,
    path: Vec<u16>,
}

impl Directory {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let path = verbatim(path)?;
        let folders = path
            .iter()
            .enumerate()
            .filter(|(_, unit)| **unit == u16::from(b'\\'))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let root = folders.get(3).map_or(path.len(), |index| index + 1);
        let (volume, rest) = path.split_at(root);
        let handle = fs::OpenOptions::new()
            .access_mode(FOLDER)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(<OsString as std::os::windows::ffi::OsStringExt>::from_wide(
                volume,
            ))?;
        let volume = Self {
            handle,
            path: volume.to_vec(),
        };
        volume.verified(&volume.handle, &[])?;
        let mut rest = rest.to_vec();
        while rest.last() == Some(&u16::from(b'\\')) {
            rest.pop();
        }
        if rest.is_empty() {
            return Ok(volume);
        }
        volume.folder(rest)
    }

    fn verified(&self, file: &fs::File, name: &[u16]) -> io::Result<()> {
        let expected = if name.is_empty() {
            self.path.clone()
        } else {
            joined(&self.path, name)
        };
        if same_text(&final_path(file)?, &expected) {
            Ok(())
        } else {
            Err(alias_refused())
        }
    }

    fn start(
        &self,
        name: &[u16],
        access: u32,
        disposition: u32,
        options: u32,
        descriptor: Option<&Descriptor>,
    ) -> io::Result<fs::File> {
        let length =
            u16::try_from(size_of_val(name)).map_err(|_| io::ErrorKind::InvalidFilename)?;
        let text = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: name.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.handle.as_raw_handle(),
            ObjectName: &text,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            SecurityDescriptor: descriptor.map_or(null(), |value| value.pointer().cast()),
            SecurityQualityOfService: null(),
        };
        let mut handle = null_mut();
        let mut block = IO_STATUS_BLOCK::default();
        // SAFETY: every pointer outlives the call, and success returns a new handle, owned here.
        let file = unsafe {
            status(NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &attributes,
                &mut block,
                null(),
                FILE_ATTRIBUTE_NORMAL,
                SHARE_ALL,
                disposition,
                options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
                null(),
                0,
            ))?;
            fs::File::from_raw_handle(handle)
        };
        self.verified(&file, name)?;
        Ok(file)
    }

    fn folder(&self, name: Vec<u16>) -> io::Result<Self> {
        let handle = self.start(&name, FOLDER, FILE_OPEN, FILE_DIRECTORY_FILE, None)?;
        let path = final_path(&handle)?;
        Ok(Self { handle, path })
    }

    /// Refuses `name` when it already names a file whose real name differs.
    fn own_name(&self, name: &[u16]) -> io::Result<()> {
        match self.start(
            name,
            FILE_READ_ATTRIBUTES,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
            None,
        ) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The folder holding `name` and the last part of `name`.
    pub(crate) fn parent(&self, name: &str) -> io::Result<(Self, OsString)> {
        let parts = parts(name)?;
        let (last, folders) = parts
            .split_last()
            .ok_or_else(|| io::Error::other("workspace parent missing"))?;
        let parent = if folders.is_empty() {
            Self {
                handle: self.handle.try_clone()?,
                path: self.path.clone(),
            }
        } else {
            self.folder(units(folders.join("\\")))?
        };
        Ok((parent, last.into()))
    }

    pub(crate) fn read(&self, name: &str) -> io::Result<fs::File> {
        self.start(
            &units(parts(name)?.join("\\")),
            FILE_GENERIC_READ,
            FILE_OPEN,
            0,
            None,
        )
    }

    pub(crate) fn create(&self, name: &OsStr) -> io::Result<fs::File> {
        self.start(
            &single(name)?,
            WRITE_ACCESS,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            Some(&Descriptor::file()?),
        )
    }

    /// Moves `file`, created here as `temporary`, over `name`.
    pub(crate) fn replace(
        &self,
        file: &fs::File,
        _temporary: &OsStr,
        name: &OsStr,
    ) -> io::Result<()> {
        let name = single(name)?;
        self.own_name(&name)?;
        retrying(|| self.rename(file, &name, REPLACE))
    }

    fn rename(&self, file: &fs::File, name: &[u16], flags: u32) -> io::Result<()> {
        let (request, size) = rename_request(self.handle.as_raw_handle(), name, flags);
        let mut block = IO_STATUS_BLOCK::default();
        // SAFETY: the request is a complete rename structure of `size` bytes, and both handles are open.
        status(unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut block,
                request.as_ptr().cast(),
                size,
                FileRenameInformationEx,
            )
        })
    }

    pub(crate) fn remove(&self, name: &OsStr) -> io::Result<()> {
        let name = single(name)?;
        retrying(|| {
            let file = self.start(
                &name,
                DELETE | FILE_READ_ATTRIBUTES,
                FILE_OPEN,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
                None,
            )?;
            let request = FILE_DISPOSITION_INFO_EX {
                Flags: FILE_DISPOSITION_FLAG_DELETE
                    | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
                    | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
            };
            let plain = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: each structure is the one its class takes, passed with its size.
            unsafe {
                check(SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfoEx,
                    (&raw const request).cast(),
                    size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
                ))
                .or_else(|_| {
                    check(SetFileInformationByHandle(
                        file.as_raw_handle(),
                        FileDispositionInfo,
                        (&raw const plain).cast(),
                        size_of::<FILE_DISPOSITION_INFO>() as u32,
                    ))
                })
            }
        })
    }

    pub(crate) fn rename_new(&self, old: &OsStr, to: &Self, new: &OsStr) -> io::Result<()> {
        let (old, new) = (single(old)?, single(new)?);
        to.own_name(&new)?;
        retrying(|| {
            let file = self.start(
                &old,
                DELETE | FILE_READ_ATTRIBUTES,
                FILE_OPEN,
                FILE_OPEN_REPARSE_POINT,
                None,
            )?;
            to.rename(&file, &new, 0)
        })
    }

    pub(crate) fn create_directory(&self, name: &OsStr) -> io::Result<Self> {
        let name = single(name)?;
        self.start(
            &name,
            FOLDER,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
            Some(&Descriptor::folder()?),
        )?;
        self.folder(name)
    }

    pub(crate) fn child(&self, name: &OsStr) -> io::Result<Self> {
        self.folder(single(name)?)
    }

    /// The target of a symbolic link, with `/` between its parts as other systems write it.
    pub(crate) fn read_link(&self, name: &OsStr) -> io::Result<Vec<u8>> {
        let file = self.start(
            &single(name)?,
            FILE_READ_ATTRIBUTES,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
            None,
        )?;
        let mut data = vec![0_u32; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize / size_of::<u32>()];
        let mut length = 0;
        // SAFETY: the buffer has the largest size a reparse point can take.
        check(unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_GET_REPARSE_POINT,
                null(),
                0,
                data.as_mut_ptr().cast(),
                MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
                &mut length,
                null_mut(),
            )
        })?;
        let bytes = data
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .take(length as usize)
            .collect::<Vec<_>>();
        link_target(&bytes).ok_or_else(link_refused)
    }

    pub(crate) fn symlink(&self, _target: &[u8], _name: &OsStr) -> io::Result<()> {
        Err(io::Error::other(
            "workspace_symlink_unsupported: symbolic links can't be created on Windows",
        ))
    }
}

fn link_target(data: &[u8]) -> Option<Vec<u8>> {
    let short = |offset: usize| {
        data.get(offset..offset + 2)
            .map(|bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    if data.get(..4)? != IO_REPARSE_TAG_SYMLINK.to_le_bytes() {
        return None;
    }
    let (start, length) = (20 + short(8)?, short(10)?);
    let text = data
        .get(start..start + length)?
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect::<Vec<_>>();
    let text = String::from_utf16(&text).ok()?;
    let text = match text.strip_prefix(r"\??\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\??\").unwrap_or(&text).to_owned(),
    };
    Some(text.replace('\\', "/").into())
}

fn parts(name: &str) -> io::Result<Vec<&str>> {
    let parts = name.split('/').collect::<Vec<_>>();
    if parts
        .iter()
        .all(|part| component_ok(part) && !matches!(*part, "." | ".."))
    {
        Ok(parts)
    } else {
        Err(alias_refused())
    }
}

fn single(name: &OsStr) -> io::Result<Vec<u16>> {
    if name.to_str().is_some_and(component_ok) {
        Ok(units(name))
    } else {
        Err(alias_refused())
    }
}

#[cfg(test)]
mod tests {
    use super::link_target;
    use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_SYMLINK;

    #[test]
    fn a_link_leads_where_windows_follows_it() {
        let link = |real: &str, shown: &str| {
            let text = |text: &str| {
                text.encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>()
            };
            let (shown, real) = (text(shown), text(real));
            let mut data = IO_REPARSE_TAG_SYMLINK.to_le_bytes().to_vec();
            for field in [
                12 + shown.len() + real.len(),
                0,
                shown.len(),
                real.len(),
                0,
                shown.len(),
            ] {
                data.extend((field as u16).to_le_bytes());
            }
            data.extend([0; 4]);
            data.extend(shown);
            data.extend(real);
            String::from_utf8(link_target(&data).unwrap()).unwrap()
        };
        assert_eq!(link(r"..\docs", "README.md"), "../docs");
        assert_eq!(link(r"\??\C:\docs", "README.md"), "C:/docs");
        assert_eq!(link(r"\??\UNC\server\share", "README.md"), "//server/share");
    }
}
