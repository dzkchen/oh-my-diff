use super::files::alias_refused;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::path::Prefix;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::MAX_PATH;
use windows_sys::Win32::Globalization::CSTR_EQUAL;
use windows_sys::Win32::Globalization::CompareStringOrdinal;
use windows_sys::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG;
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

pub(crate) const SEPARATORS: [char; 3] = ['/', '\\', ':'];

const VERBATIM: &str = r"\\?\";
const VERBATIM_VOLUME: &str = r"\\?\Volume{";
const LINKS: usize = 40;

/// The path with its links followed, in the one spelling every comparison uses.
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    let mut links = LINKS;
    plain(&units(fs::canonicalize(unlinked(path, &mut links)?)?))
}

/// `path` with each link on it replaced by its target, so that opening the result reaches no other computer.
fn unlinked(path: &Path, links: &mut usize) -> io::Result<PathBuf> {
    let mut real = PathBuf::new();
    for part in local(path)?.components() {
        real.push(part);
        if !matches!(part, Component::Normal(_)) || !fs::symlink_metadata(&real)?.is_symlink() {
            continue;
        }
        let target = fs::read_link(&real)?;
        if target
            .to_str()
            .and_then(|target| target.strip_prefix(VERBATIM_VOLUME)?.split_once(r"}\"))
            .is_some_and(|(_, inside)| inside.is_empty())
        {
            continue;
        }
        *links = links
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("linked_path_refused: too many links"))?;
        real.pop();
        real = unlinked(&real.join(target), links)?;
    }
    Ok(real)
}

/// Refuses a path that leads to another computer, itself or through a link, without opening it there.
pub(crate) fn stays_local(path: &Path) -> io::Result<()> {
    let mut links = LINKS;
    unlinked(path, &mut links).map(drop)
}

/// `path` made absolute, refusing any but a local drive by its text, because just opening a network path sends the user's sign-in to its server.
pub(super) fn local(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind()
    {
        let root = [drive, b':', b'\\', 0].map(u16::from);
        // SAFETY: the root ends in a NUL.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOTE {
            return Ok(path);
        }
    }
    Err(io::Error::other(
        "local_path_required: the path isn't on a drive of this computer",
    ))
}

/// An absolute path as mods read it: `C:/folder`, which every program takes and a mod can split at `/`.
pub fn slashed(path: &Path) -> PathBuf {
    path.to_str().map_or_else(
        || path.to_path_buf(),
        |path| {
            let path = path
                .strip_prefix(r"\\?\")
                .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
                .unwrap_or(path);
            path.replace('\\', "/").into()
        },
    )
}

/// Fills `bytes` with random data fit for a secret.
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    // SAFETY: the buffer is writable for the length passed.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!("random_unavailable: {status:#x}")));
    }
    Ok(())
}

/// A relative path as stored and compared: its parts joined with `/`, or `None` when it can't be written that way.
pub fn portable(path: &Path) -> Option<String> {
    let parts = path
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str().filter(|name| component_ok(name)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("/"))
}

/// Refuses a name Windows would read as something else: a stream, a device, or another name once trimmed.
pub(crate) fn component_ok(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let numbered = |prefix: &str| {
        stem.get(..3)
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            && stem.chars().count() == 4
            && stem
                .chars()
                .last()
                .is_some_and(|digit| matches!(digit, '0'..='9' | '¹' | '²' | '³'))
    };
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|character| character.is_control() || r#"<>:"|?*\/"#.contains(character))
        && !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
            .iter()
            .any(|device| stem.eq_ignore_ascii_case(device))
        && !numbered("COM")
        && !numbered("LPT")
}

/// Compares two environment variable names as the system does.
pub(crate) fn same_name(left: &str, right: &str) -> bool {
    same_text(&units(left), &units(right))
}

pub(super) fn units(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().collect()
}

pub(super) fn terminated(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut wide = units(text);
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    Ok(wide)
}

pub(super) fn same_text(left: &[u16], right: &[u16]) -> bool {
    let (Ok(left_length), Ok(right_length)) =
        (i32::try_from(left.len()), i32::try_from(right.len()))
    else {
        return false;
    };
    left.len() == right.len()
        && (left.is_empty()
            // SAFETY: both pointers cover the lengths passed with them.
            || unsafe {
                CompareStringOrdinal(
                    left.as_ptr(),
                    left_length,
                    right.as_ptr(),
                    right_length,
                    1,
                )
            } == CSTR_EQUAL)
}

/// `path` as an absolute `\\?\` path with only backslashes, which no later step trims or shortens.
pub(super) fn verbatim(path: &Path) -> io::Result<Vec<u16>> {
    let path = units(local(path)?);
    if path.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let prefix = units(VERBATIM);
    let rest = path.strip_prefix(prefix.as_slice()).unwrap_or(&path);
    Ok(prefix
        .into_iter()
        .chain(rest.iter().map(|unit| match *unit {
            0x2f => 0x5c,
            unit => unit,
        }))
        .collect())
}

/// The ordinary spelling of a `\\?\` path, refused where the system would read it as another file.
pub(super) fn plain(path: &[u16]) -> io::Result<PathBuf> {
    let path = path
        .strip_prefix(units(VERBATIM).as_slice())
        .unwrap_or(path);
    let path = PathBuf::from(OsString::from_wide(path));
    if local(&path)?.as_os_str() == path.as_os_str() {
        Ok(path)
    } else {
        Err(alias_refused())
    }
}

/// `path` for a call that takes at most 260 characters unless it starts with `\\?\`.
pub(super) fn terminated_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut path = verbatim(path)?;
    if path.len() - VERBATIM.len() < MAX_PATH as usize {
        path.drain(..VERBATIM.len());
    }
    path.push(0);
    Ok(path)
}

/// The file names a bare program name may stand for, in order; a batch file is found only to be refused by name.
pub fn program_names(name: &str) -> Vec<String> {
    let known = ["exe", "com", "cmd", "bat"];
    if Path::new(name).extension().is_some_and(|extension| {
        known
            .iter()
            .any(|suffix| extension.eq_ignore_ascii_case(suffix))
    }) {
        return vec![name.to_owned()];
    }
    known.map(|suffix| format!("{name}.{suffix}")).into()
}

pub fn startable(program: &Path) -> Result<(), String> {
    let name = program
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let trimmed = name
        .split(':')
        .next()
        .unwrap_or(&name)
        .trim_end_matches(['.', ' ']);
    let extension = Path::new(trimmed)
        .extension()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "bat" || extension == "cmd" {
        return Err(format!(
            "exec_program_batch_unsupported: {name} is a batch file; run the program it starts, such as node with a script path"
        ));
    }
    if trimmed != name || extension != "exe" && extension != "com" {
        return Err("exec_program_unavailable".to_owned());
    }
    Ok(())
}

pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || br"/\._-+=:@~".contains(&byte))
    {
        text.to_owned()
    } else if text.contains(['$', '`', '"']) {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        format!("\"{text}\"")
    }
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    let slashes = |path: &Path| units(path.as_os_str().to_string_lossy().replace('/', "\\"));
    same_text(&slashes(left), &slashes(right))
}

/// The path in a `file://` address, which has a slash before the drive.
pub(crate) fn url_path(path: &str) -> &str {
    path.strip_prefix('/')
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(path)
}

pub const TEMPORARY_NAMES: &[&str] = &["TEMP", "TMP", "TMPDIR"];

/// What a sandboxed program keeps of the host's environment, besides `PATH` and the language.
pub const SANDBOX_ENVIRONMENT: &[&str] = &[
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ComSpec",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "SystemDrive",
    "SystemRoot",
    "windir",
];

/// The folders a sandboxed program believes are the user's own.
pub const HOME_NAMES: &[&str] = &["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

/// The name the runner knows a package's file by, which has only forward slashes.
pub(crate) fn module_name(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// What an unsandboxed program keeps of the host's environment, besides `PATH`.
pub(crate) const PROGRAM_ENVIRONMENT: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "COMPUTERNAME",
    "ComSpec",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOCALAPPDATA",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "PUBLIC",
    "SESSIONNAME",
    "SSH_AUTH_SOCK",
    "SystemDrive",
    "SystemRoot",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "windir",
];

/// Names that choose which code or which folders a program uses.
pub(crate) const RESERVED_ENVIRONMENT: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMSPEC",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "PATHEXT",
    "PROGRAMDATA",
    "PSMODULEPATH",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];
pub(crate) const RESERVED_PREFIXES: &[&str] = &[
    "_NT_",
    "__COMPAT_",
    "COMMONPROGRAM",
    "COMPLUS_",
    "COR_",
    "CORECLR_",
    "DOTNET_",
    "PROGRAMFILES",
    "PROGRAMW6432",
];
