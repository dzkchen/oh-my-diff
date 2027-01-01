use super::access::token;
use super::check;
use super::files::SHARE_ALL;
use super::names::units;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA;
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::WriteConsoleW;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::GetCurrentThread;
use windows_sys::Win32::System::Threading::GetThreadTimes;
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;
use windows_sys::Win32::UI::Shell::FOLDERID_ProgramData;
use windows_sys::Win32::UI::Shell::FOLDERID_ProgramFiles;
use windows_sys::Win32::UI::Shell::FOLDERID_ProgramFilesX86;
use windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData;
use windows_sys::Win32::UI::Shell::FOLDERID_System;
use windows_sys::Win32::UI::Shell::FOLDERID_SystemX86;
use windows_sys::Win32::UI::Shell::FOLDERID_Windows;
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;
use windows_sys::Win32::UI::Shell::KF_FLAG_DEFAULT_PATH;
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
use windows_sys::core::GUID;

/// Copies a string the shell allocated and frees it.
pub(super) fn shell_path(text: *mut u16) -> PathBuf {
    let mut length = 0;
    // SAFETY: `text` ends in a NUL and is freed once, after the copy.
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        let path = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(
            text, length,
        )));
        CoTaskMemFree(text.cast());
        path
    }
}

pub(super) fn known_folder(id: &GUID, flags: u32) -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: success fills `path` with a string freed by `shell_path`.
    let result = unsafe { SHGetKnownFolderPath(id, flags, null_mut(), &mut path) };
    if result != 0 || path.is_null() {
        return Err(io::Error::other(format!(
            "known_folder_unavailable: error {result:#010x}"
        )));
    }
    Ok(shell_path(path))
}

fn default_folders<const N: usize>(ids: [GUID; N]) -> Vec<PathBuf> {
    ids.iter()
        .filter_map(|id| known_folder(id, KF_FLAG_DEFAULT_PATH as u32).ok())
        .collect()
}

pub(super) fn windows_folder() -> io::Result<PathBuf> {
    known_folder(&FOLDERID_Windows, 0)
}

fn profile() -> io::Result<PathBuf> {
    // SAFETY: the pseudo handle is always valid.
    let token = token(unsafe { GetCurrentProcess() })?;
    let mut path = vec![0_u16; 1024];
    loop {
        let mut length = path.len() as u32;
        // SAFETY: the pointer covers the length passed with it.
        let found = check(unsafe {
            GetUserProfileDirectoryW(token.as_raw_handle(), path.as_mut_ptr(), &mut length)
        });
        match found {
            Ok(()) => {
                let end = path.iter().position(|unit| *unit == 0).unwrap_or(0);
                let folder = PathBuf::from(OsString::from_wide(&path[..end]));
                return if folder.is_absolute() {
                    Ok(folder)
                } else {
                    Err(io::ErrorKind::NotFound.into())
                };
            }
            Err(error) if length as usize <= path.len() => return Err(error),
            Err(_) => path.resize(length as usize, 0),
        }
    }
}

/// The profile folder the system records for the user, whatever the environment says.
pub fn home() -> Option<PathBuf> {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    if let Some(home) = HOME.get() {
        return Some(home.clone());
    }
    let home = profile().ok()?;
    Some(HOME.get_or_init(|| home).clone())
}

/// Every folder a program may take for the user's home.
pub(crate) fn homes() -> Result<Vec<PathBuf>, String> {
    homes_with(home())
}

pub(super) fn homes_with(profile: Option<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut homes = vec![canonical_or(&profile.ok_or_else(home_unavailable)?)];
    let joined = std::env::var_os("HOMEDRIVE")
        .zip(std::env::var_os("HOMEPATH"))
        .map(|(mut drive, path)| {
            drive.push(path);
            drive
        });
    for home in [
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOME"),
        joined,
    ]
    .into_iter()
    .flatten()
    .map(|home| canonical_or(Path::new(&home)))
    {
        if home.is_absolute() && home.parent().is_some() && !homes.contains(&home) {
            homes.push(home);
        }
    }
    Ok(homes)
}

/// Options every git call here needs on this system.
pub(crate) const GIT_OPTIONS: &[&str] = &["-c", "core.longpaths=true"];

/// Git's setting for a hooks folder that can't hold any. Git takes `/dev/null/HOOK` for a file on the current drive.
pub(crate) const NO_HOOKS: &str = "core.hooksPath=//./NUL";

/// A program the system installs, with a cleared environment whose `PATH` holds only system folders.
pub fn system_command(program: &str) -> io::Result<Command> {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    let path = codex_utils_path::system_executable(name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("system_program_missing: {name} isn't installed for all users"),
        )
    })?;
    let mut command = Command::new(path);
    command
        .env_clear()
        .env("PATH", codex_utils_path::system_path()?)
        .env("SystemRoot", windows_folder()?);
    if let Some(home) = home() {
        command.env("USERPROFILE", home);
    }
    Ok(command)
}

/// Codex's own system-wide configuration file.
pub fn system_configuration() -> io::Result<PathBuf> {
    Ok(known_folder(&FOLDERID_ProgramData, 0)?.join(r"OpenAI\Codex\config.toml"))
}

/// The user's console, which takes text and not bytes: bytes would be read in an old code page.
pub struct Console(fs::File);

impl io::Write for Console {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = units(&*String::from_utf8_lossy(bytes));
        for part in text.chunks(4096) {
            // SAFETY: the pointer covers the length passed with it.
            check(unsafe {
                WriteConsoleW(
                    self.0.as_raw_handle(),
                    part.as_ptr(),
                    part.len() as u32,
                    null_mut(),
                    null(),
                )
            })?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Opens the user's terminal for a question and its answer.
pub fn terminal() -> io::Result<(fs::File, Console)> {
    let open = |name| fs::OpenOptions::new().read(true).write(true).open(name);
    Ok((open("CONIN$")?, Console(open("CONOUT$")?)))
}

pub(crate) fn temporary_roots() -> Vec<PathBuf> {
    ["TMP", "TEMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain([std::env::temp_dir()])
        .chain(home().map(|home| home.join(r"AppData\Local\Temp")))
        .chain(windows_folder().map(|folder| folder.join("Temp")))
        .map(|path| canonical_or(&path))
        .collect()
}

/// Whether `program` is where only an administrator puts programs; a few folders inside those are open to everyone.
pub(crate) fn installed(program: &Path) -> bool {
    let changeable = |path: &Path| {
        [FILE_WRITE_DATA, DELETE, WRITE_DAC]
            .into_iter()
            .any(|access| {
                fs::OpenOptions::new()
                    .access_mode(access)
                    .share_mode(SHARE_ALL)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(path)
                    .map_or_else(
                        |error| {
                            !matches!(
                                error.kind(),
                                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                            )
                        },
                        |_| true,
                    )
            })
    };
    system_roots().iter().any(|root| {
        program.starts_with(root)
            && !program
                .ancestors()
                .take_while(|path| path != root)
                .any(changeable)
    })
}

pub fn system_roots() -> Vec<PathBuf> {
    default_folders([
        FOLDERID_System,
        FOLDERID_SystemX86,
        FOLDERID_ProgramFiles,
        FOLDERID_ProgramFilesX86,
    ])
    .iter()
    .map(|folder| canonical_or(folder))
    .collect()
}

pub(crate) fn inherited_socket(_name: &str) -> Option<PathBuf> {
    None
}

pub(crate) fn thread_cpu_nanos() -> u64 {
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the pseudo handle is always valid and every result is writable.
    let known = unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) } != 0;
    let ticks =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    if known {
        (ticks(times[2]) + ticks(times[3])) * 100
    } else {
        0
    }
}

/// Windows ships no database shell, and a fixed path to one would be a path anyone can create.
pub(crate) const SQLITE: Option<&str> = None;

const ROAMING_STORES: &[&str] = &[
    "Composer\\auth.json",
    "GitHub CLI",
    "gcloud",
    "gnupg",
    "Microsoft\\Credentials",
    "Microsoft\\Protect",
    "Microsoft\\Crypto",
    "Microsoft\\Vault",
    "Microsoft\\SystemCertificates",
    "Mozilla",
    "MySQL",
    "Opera Software",
    "postgresql",
    "rclone",
    "terraform.d\\credentials.tfrc.json",
    "Code\\User\\globalStorage",
    "Code - Insiders\\User\\globalStorage",
    "Cursor\\User\\globalStorage",
    "VSCodium\\User\\globalStorage",
    "Windsurf\\User\\globalStorage",
    "FileZilla",
    "Slack",
    "discord",
];
const LOCAL_STORES: &[&str] = &[
    "Microsoft\\Credentials",
    "Microsoft\\Vault",
    "Microsoft\\Edge\\User Data",
    "Microsoft\\TokenBroker",
    "Microsoft\\IdentityCache",
    "Google\\Chrome\\User Data",
    "Chromium\\User Data",
    "BraveSoftware",
    "Vivaldi\\User Data",
    "Mozilla",
    "github-copilot",
    "glab-cli",
];

/// Credential folders and files only this system has, besides the ones below a home, and the usual Codex home, which
/// holds the user's sign-in also while `CODEX_HOME` names another.
pub(crate) fn credential_stores() -> Result<Vec<PathBuf>, String> {
    let mut stores = homes()?
        .iter()
        .map(|home| home.join(".codex"))
        .collect::<Vec<_>>();
    for (id, default, names) in [
        (&FOLDERID_RoamingAppData, r"AppData\Roaming", ROAMING_STORES),
        (&FOLDERID_LocalAppData, r"AppData\Local", LOCAL_STORES),
    ] {
        let mut bases = homes()?
            .iter()
            .map(|home| home.join(default))
            .collect::<Vec<_>>();
        if let Ok(folder) = known_folder(id, 0)
            && !bases.contains(&folder)
        {
            bases.push(folder);
        }
        stores.extend(
            bases
                .iter()
                .flat_map(|base| names.iter().map(|name| base.join(name))),
        );
    }
    Ok(stores)
}

fn home_unavailable() -> String {
    "home_unavailable: the user's home folder can't be resolved, so its credentials can't be protected".to_owned()
}

fn canonical_or(path: &Path) -> PathBuf {
    crate::canonical(path).unwrap_or_else(|_| path.to_owned())
}
