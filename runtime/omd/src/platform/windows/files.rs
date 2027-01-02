use super::access::open_lock;
use super::check;
use super::names::local;
use super::names::plain;
use super::names::same_text;
use super::names::units;
use super::names::verbatim;
use crate::platform::FileKind;
use crate::platform::FileStatus;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::mem::offset_of;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION;
use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::Foundation::ERROR_NOT_SUPPORTED;
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::FILE_ADD_FILE;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_INFO_BY_HANDLE_CLASS;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::FILE_RENAME_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows_sys::Win32::Storage::FileSystem::FILE_STANDARD_INFO;
use windows_sys::Win32::Storage::FileSystem::FILE_TYPE_DISK;
use windows_sys::Win32::Storage::FileSystem::FileAttributeTagInfo;
use windows_sys::Win32::Storage::FileSystem::FileBasicInfo;
use windows_sys::Win32::Storage::FileSystem::FileIdInfo;
use windows_sys::Win32::Storage::FileSystem::FileRenameInfoEx;
use windows_sys::Win32::Storage::FileSystem::FileStandardInfo;
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandleEx;
use windows_sys::Win32::Storage::FileSystem::GetFileType;
use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;

pub(super) const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Replace the target, keep its open readers on the old bytes, and ignore its read-only attribute.
pub(super) const REPLACE: u32 = 0x1 | 0x2 | 0x40;
const NAME_SURROGATE: u32 = 0x2000_0000;
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;

pub(super) fn link_refused() -> io::Error {
    io::Error::other("linked_path_refused: a folder link or junction is on the path")
}

pub(super) fn alias_refused() -> io::Error {
    io::Error::other("path_alias_refused: the path names a file by another name")
}

fn information<T>(file: &fs::File, class: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: the buffer is `T`, the structure `class` fills, and success initializes it.
    unsafe {
        check(GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            value.as_mut_ptr().cast(),
            size_of::<T>() as u32,
        ))?;
        Ok(value.assume_init())
    }
}

/// The volume and file id; volumes without 128-bit ids fall back to the 64-bit index.
fn identity(file: &fs::File) -> io::Result<(u64, u128)> {
    if let Ok(info) = information::<FILE_ID_INFO>(file, FileIdInfo)
        && info.FileId.Identifier != [0; 16]
    {
        return Ok((
            info.VolumeSerialNumber,
            u128::from_le_bytes(info.FileId.Identifier),
        ));
    }
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: success initializes the structure.
    let info = unsafe {
        check(GetFileInformationByHandle(
            file.as_raw_handle(),
            info.as_mut_ptr(),
        ))?;
        info.assume_init()
    };
    Ok((
        info.dwVolumeSerialNumber.into(),
        u128::from(info.nFileIndexHigh) << 32 | u128::from(info.nFileIndexLow),
    ))
}

fn unix_time(ticks: i64) -> (i64, i64) {
    let ticks = ticks - UNIX_EPOCH;
    (
        ticks.div_euclid(10_000_000),
        ticks.rem_euclid(10_000_000) * 100,
    )
}

impl FileStatus {
    pub fn of(file: &fs::File) -> io::Result<Self> {
        let basic: FILE_BASIC_INFO = information(file, FileBasicInfo)?;
        let standard: FILE_STANDARD_INFO = information(file, FileStandardInfo)?;
        let (volume, id) = identity(file)?;
        let linked = basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && information::<FILE_ATTRIBUTE_TAG_INFO>(file, FileAttributeTagInfo)?.ReparseTag
                & NAME_SURROGATE
                != 0;
        let modified = unix_time(basic.LastWriteTime);
        let changed = match basic.ChangeTime {
            0 => modified,
            ticks => unix_time(ticks),
        };
        Ok(Self {
            kind: if linked {
                FileKind::Symlink
            } else if basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                FileKind::Directory
            } else {
                FileKind::File
            },
            stamp: (
                volume,
                id,
                standard.EndOfFile as u64,
                modified.0,
                modified.1,
                changed.0,
                changed.1,
            ),
            links: standard.NumberOfLinks.into(),
            mode: basic.FileAttributes,
        })
    }

    /// Describes a final link itself.
    pub fn at(path: &Path) -> io::Result<Self> {
        Self::of(&inspect(path, FILE_FLAG_OPEN_REPARSE_POINT)?)
    }

    pub fn followed(path: &Path) -> io::Result<Self> {
        Self::of(&inspect(path, 0)?)
    }

    pub(crate) fn executable(&self) -> bool {
        false
    }
}

fn inspect(path: &Path, flags: u32) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
        .open(path)
}

/// The path the system gives an open file, with every short name spelled out.
pub(super) fn final_path(file: &fs::File) -> io::Result<Vec<u16>> {
    let mut path = vec![0_u16; 512];
    loop {
        // SAFETY: the pointer covers the length passed with it.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                0,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < path.len() {
            path.truncate(length);
            return Ok(path);
        }
        path.resize(length + 1, 0);
    }
}

/// `path` as the disk spells it, refusing one whose existing part is reached through a link or an alias.
pub(crate) fn spelled(path: PathBuf) -> io::Result<PathBuf> {
    let path = local(&path)?;
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    let file = loop {
        match inspect(existing, FILE_FLAG_OPEN_REPARSE_POINT) {
            Ok(file) => break file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    return Err(error);
                };
                missing.push(name);
                existing = parent;
            }
            Err(error) => return Err(error),
        }
    };
    if !missing.is_empty() && FileStatus::of(&file)?.is_symlink() {
        return Err(link_refused());
    }
    let found = final_path(&file)?;
    if !same_text(&found, &verbatim(existing)?) {
        return Err(alias_refused());
    }
    let mut spelled = plain(&found)?;
    spelled.extend(missing.into_iter().rev());
    Ok(spelled)
}

/// Refuses an opened link, pipe or device.
pub(super) fn regular(file: fs::File) -> io::Result<fs::File> {
    // SAFETY: `file` owns an open handle.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(io::Error::other("regular_file_required"));
    }
    if FileStatus::of(&file)?.is_symlink() {
        return Err(link_refused());
    }
    Ok(file)
}

/// Opens a file for reading, refusing a link, pipe or device.
pub fn open_no_follow(path: &Path) -> io::Result<fs::File> {
    regular(
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(local(path)?)?,
    )
}

pub(crate) fn touch(path: &Path) -> io::Result<()> {
    regular(
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?,
    )?
    .set_modified(std::time::SystemTime::now())
}

pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .sync_all()
}

pub(crate) fn barrier(file: &fs::File) -> io::Result<()> {
    file.sync_all()
}

pub(super) fn is_code(error: &io::Error, codes: &[u32]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&(code as u32)))
}

/// Repeats a rename that a scanner or a reader without delete sharing blocks, for about half a second.
pub(super) fn retrying(mut rename: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut wait = Duration::from_millis(1);
    loop {
        match rename() {
            Err(error)
                if is_code(&error, &[ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION])
                    && wait < Duration::from_millis(500) =>
            {
                std::thread::sleep(wait);
                wait *= 2;
            }
            result => return result,
        }
    }
}

/// A rename request for `name`, in aligned storage.
pub(super) fn rename_request(root: *mut c_void, name: &[u16], flags: u32) -> (Vec<usize>, u32) {
    let size = size_of::<FILE_RENAME_INFO>() + size_of_val(name);
    let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let request = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer is aligned and holds the header plus the whole name.
    unsafe {
        (*request).Anonymous.Flags = flags;
        (*request).RootDirectory = root;
        (*request).FileNameLength = size_of_val(name) as u32;
        let text = request
            .cast::<u8>()
            .add(offset_of!(FILE_RENAME_INFO, FileName));
        std::ptr::copy_nonoverlapping(name.as_ptr(), text.cast(), name.len());
    }
    (buffer, size as u32)
}

fn move_file(old: &Path, new: &Path, flags: u32) -> io::Result<()> {
    let terminated = |path: &Path| verbatim(path).map(|path| [path, vec![0]].concat());
    let (old, new) = (terminated(old)?, terminated(new)?);
    // SAFETY: both strings end in a NUL.
    check(unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), flags) })
}

/// Puts a finished file in place of `path`, also while others read the old one.
pub(crate) fn replace(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    let name = verbatim(path)?;
    retrying(|| {
        let (request, size) = rename_request(std::ptr::null_mut(), &name, REPLACE);
        // SAFETY: the request is a complete FILE_RENAME_INFO of `size` bytes.
        let renamed = check(unsafe {
            SetFileInformationByHandle(
                file.as_file().as_raw_handle(),
                FileRenameInfoEx,
                request.as_ptr().cast(),
                size,
            )
        });
        match renamed {
            Err(error)
                if is_code(
                    &error,
                    &[
                        ERROR_INVALID_PARAMETER,
                        ERROR_INVALID_FUNCTION,
                        ERROR_NOT_SUPPORTED,
                    ],
                ) =>
            {
                move_file(file.path(), path, MOVEFILE_REPLACE_EXISTING)
            }
            result => result,
        }
    })
}

pub(crate) fn persist_new(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    rename_new(file.path(), path)
}

/// Renames onto a target the caller found absent.
pub(crate) fn rename(old: &Path, new: &Path) -> io::Result<()> {
    rename_new(old, new)
}

/// Makes a bare repository read its objects in the folder `objects`.
pub(crate) fn share_objects(repository: &Path, objects: &Path) -> io::Result<()> {
    fs::write(
        repository.join("objects/info/alternates"),
        format!("{}\n", objects.display()),
    )
}

/// The variable that sends Git's new objects to a shared folder, where `share_objects` alone doesn't.
pub(crate) fn object_store(objects: &Path) -> Option<(&'static str, &Path)> {
    Some(("GIT_OBJECT_DIRECTORY", objects))
}

/// Renames a file or folder onto an absent target.
pub(crate) fn rename_new(old: &Path, new: &Path) -> io::Result<()> {
    retrying(|| move_file(old, new, 0))
}

pub(crate) fn read_exact_at(
    file: &fs::File,
    mut bytes: &mut [u8],
    mut offset: u64,
) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !bytes.is_empty() {
        match file.seek_read(bytes, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read => {
                bytes = &mut bytes[read..];
                offset += read as u64;
            }
        }
    }
    Ok(())
}

pub(super) fn joined(folder: &[u16], name: &[u16]) -> Vec<u16> {
    let separator = units(r"\");
    let gap = if folder.ends_with(&separator) {
        &[][..]
    } else {
        separator.as_slice()
    };
    [folder, gap, name].concat()
}

/// Takes the lock in `path`, waiting at most `limit` for its holder or for a program that has it open alone.
pub(crate) fn lock_within(path: &Path, limit: Duration) -> io::Result<fs::File> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match open_lock(path) {
            Ok(file) => match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(error)) => return Err(error),
            },
            Err(error) if is_code(&error, &[ERROR_SHARING_VIOLATION]) => {}
            Err(error) => return Err(error),
        }
        if std::time::Instant::now() >= deadline {
            return Err(crate::platform::store_busy());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Removes the empty folder the sandbox helper leaves where a repository has no `.git` when it is ended early.
pub(crate) fn remove_placeholder(folder: &Path) {
    for wait in [0, 10, 40, 100] {
        std::thread::sleep(Duration::from_millis(wait));
        if !fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_none())
            || fs::remove_dir(folder).is_ok()
        {
            return;
        }
    }
}

/// Removes a folder whose files a program that just ended, or a scanner, may still hold for a moment.
pub fn remove_scratch(folder: &Path) {
    let _ = retrying(|| fs::remove_dir_all(folder));
}
