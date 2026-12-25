use std::ffi::OsStr;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use windows_sys::Win32::Globalization::CSTR_EQUAL;
use windows_sys::Win32::Globalization::CompareStringOrdinal;

pub(crate) const SEPARATORS: [char; 3] = ['/', '\\', ':'];

const VERBATIM: &str = r"\\?\";
const VERBATIM_UNC: &str = r"\\?\UNC\";

pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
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
    let text = path.as_os_str();
    let wide = units(text);
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if text.as_encoded_bytes().starts_with(VERBATIM.as_bytes()) {
        return Ok(wide
            .into_iter()
            .map(|unit| {
                if unit == u16::from(b'/') {
                    u16::from(b'\\')
                } else {
                    unit
                }
            })
            .collect());
    }
    let absolute = units(std::path::absolute(path)?);
    let slashes = units(r"\\");
    let (prefix, rest) = match absolute.strip_prefix(slashes.as_slice()) {
        Some(share) => (VERBATIM_UNC, share),
        None => (VERBATIM, absolute.as_slice()),
    };
    Ok(units(prefix)
        .into_iter()
        .chain(rest.iter().copied())
        .collect())
}

/// The ordinary spelling of a `\\?\` path.
pub(super) fn plain(path: &[u16]) -> PathBuf {
    let (share, disk) = (units(VERBATIM_UNC), units(VERBATIM));
    let text = if let Some(rest) = path.strip_prefix(share.as_slice()) {
        units(r"\\")
            .into_iter()
            .chain(rest.iter().copied())
            .collect()
    } else {
        path.strip_prefix(disk.as_slice()).unwrap_or(path).to_vec()
    };
    PathBuf::from(OsString::from_wide(&text))
}

/// The file names a bare program name may stand for, in order; a batch file is found only to be refused by name.
pub(crate) fn program_names(name: &str) -> Vec<String> {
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

pub(crate) fn startable(program: &Path) -> Result<(), String> {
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

pub(crate) const TEMPORARY_NAMES: &[&str] = &["TEMP", "TMP", "TMPDIR"];

/// What a sandboxed program keeps of the host's environment, besides `PATH` and the language.
pub(crate) const SANDBOX_ENVIRONMENT: &[&str] = &[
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
pub(crate) const HOME_NAMES: &[&str] = &["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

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
