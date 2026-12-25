//! Runs one program in a Windows process container, from the policy the Linux helper takes too.
//! The host starts this helper in a job that ends it and everything it started.

use codex_omd_sandbox::Network;
use codex_omd_sandbox::Policy;
use mxc_sdk::v1;
use mxc_sdk::v1::ContainerRequest;
use mxc_sdk::v1::Containment;
use mxc_sdk::v1::FilesystemPolicy;
use mxc_sdk::v1::NetworkAction;
use mxc_sdk::v1::NetworkEgressPolicy;
use mxc_sdk::v1::NetworkIngressPolicy;
use mxc_sdk::v1::NetworkPolicy;
use mxc_sdk::v1::UiPolicy;
use mxc_sdk::v1::configs::ProcessContainerConfig;
use mxc_sdk::v1::configs::ProcessContainerUi;
use mxc_sdk::v1::configs::ProcessContainerUiIsolation;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Memory::MEM_COMMIT;
use windows_sys::Win32::System::Memory::MEM_RESERVE;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Memory::VirtualAlloc;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_RAMDISK;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOVABLE;
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

const USAGE: &str = "usage: omd-sandbox --policy JSON -- PROGRAM [ARGS...]";
/// The launch takes about 1.5 ms longer for each denied path.
const DENIED: usize = 1024;
const SPARE: usize = 4 * 1024 * 1024;
const OUT_OF_MEMORY: [&str; 6] = [
    "error(1455)",
    "800705af",
    "error(1450)",
    "800705aa",
    "error(8)",
    "80070008",
];

// The event tracing `mxc-sdk` links to is in this library, which it leaves the application to name.
#[link(name = "advapi32")]
unsafe extern "system" {}

pub(crate) fn run() -> i32 {
    let mut arguments = std::env::args_os().skip(1).map(OsString::into_string);
    if std::env::args_os()
        .nth(1)
        .is_some_and(|first| first == "--status")
    {
        return match available() {
            Ok(()) => {
                println!("Windows process containers");
                0
            }
            Err(error) => {
                println!("{error}");
                1
            }
        };
    }
    let launched = (|| {
        let mut next = || {
            arguments
                .next()
                .ok_or(USAGE)?
                .map_err(|_| "sandbox_arguments_invalid: not Unicode")
        };
        let policy = match next()?.as_str() {
            "--policy" => next()?,
            "--policy-file" => policy_file(Path::new(&next()?), &next()?)?,
            _ => return Err(USAGE.to_owned()),
        };
        if next()? != "--" {
            return Err(USAGE.to_owned());
        }
        let argv = std::iter::once(next()?.clone())
            .chain(std::iter::from_fn(|| next().ok()))
            .collect::<Vec<_>>();
        let policy = serde_json::from_str(&policy)
            .map_err(|error| format!("sandbox_policy_invalid: {error}"))?;
        launch(&policy, &argv)
    })();
    launched.unwrap_or_else(|error| {
        let failed =
            error.starts_with("sandbox_unavailable") || error.starts_with("sandbox_launch_failed");
        let error = if failed && out_of_memory() {
            codex_omd_sandbox::MEMORY_LOW.into()
        } else {
            error
        };
        eprintln!("omd-sandbox: {error}");
        126
    })
}

/// Windows reports a lack of memory with many codes, so asking for some tells it apart from a sandbox that's missing.
fn out_of_memory() -> bool {
    // SAFETY: this memory is new, unused, and gone with this process, which is about to end.
    unsafe {
        VirtualAlloc(
            std::ptr::null(),
            SPARE,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
        .is_null()
    }
}

fn available() -> Result<(), String> {
    let probe = v1::probe(None).map_err(|error| format!("sandbox_unavailable: {error}"))?;
    if let Some(error) = probe.error {
        return Err(format!("sandbox_unavailable: {error}"));
    }
    let facts = probe.probes;
    if facts.base_container_api_present
        && facts.base_container_supports_deny_paths
        && facts.base_container_supports_ingress_host_loopback_allow
    {
        return Ok(());
    }
    Err("sandbox_unavailable: this Windows can't confine programs yet; install the latest Windows updates".into())
}

fn policy_file(path: &Path, digest: &str) -> Result<String, String> {
    let policy = std::fs::read(path).map_err(|error| format!("sandbox_policy_invalid: {error}"));
    let _ = std::fs::remove_file(path);
    let policy = policy?;
    if codex_omd_sandbox::digest(&policy) != digest {
        return Err("sandbox_policy_invalid: the file changed".into());
    }
    String::from_utf8(policy).map_err(|error| format!("sandbox_policy_invalid: {error}"))
}

fn launch(policy: &Policy, argv: &[String]) -> Result<i32, String> {
    if policy.container_boundary || policy.abi.is_some() {
        return Err("sandbox_policy_invalid: Windows has no container boundary".into());
    }
    let program = Path::new(&argv[0]);
    let kind = program.extension().unwrap_or_default();
    if !program.is_absolute()
        || !["exe", "com"]
            .iter()
            .any(|known| kind.eq_ignore_ascii_case(known))
    {
        return Err(
            "exec_program_unavailable: only an .exe file with its full path can start".into(),
        );
    }
    if !policy.unix_sockets.is_empty() {
        return Err("exec_socket_unavailable: Windows can't limit a program to one socket".into());
    }
    let mut environment = environment()?;
    git_settings(policy, &mut environment);
    // SAFETY: nothing else runs in this process yet. Windows would build the folder's path from the program's `USERPROFILE`.
    unsafe {
        std::env::remove_var("USERPROFILE");
        std::env::set_var("LOCALAPPDATA", local_folder()?);
    }
    let action = |allowed| {
        if allowed {
            NetworkAction::Allow
        } else {
            NetworkAction::Deny
        }
    };
    let _placeholders = placeholders(policy);
    let network = action(policy.network == Network::All);
    let mut egress = NetworkEgressPolicy::default();
    egress.default = Some(network.clone());
    let mut container = ProcessContainerConfig::default();
    container.capabilities = vec!["registryRead".into()];
    let mut ui = ProcessContainerUi::default();
    ui.isolation = ProcessContainerUiIsolation::Desktop;
    container.ui = Some(ui);
    let current =
        std::env::current_dir().map_err(|error| format!("sandbox_folder_unavailable: {error}"))?;
    let request = ContainerRequest {
        working_directory: Some(text(&current)?),
        environment: Some(environment),
        filesystem: Some(filesystem(policy)?),
        network: Some(NetworkPolicy {
            egress: Some(egress),
            ingress: Some(NetworkIngressPolicy {
                default: Some(network),
                host_loopback: Some(action(policy.loopback || policy.network == Network::All)),
            }),
            ..Default::default()
        }),
        ui: Some(UiPolicy {
            disable: false,
            ..Default::default()
        }),
        containment: Containment::ProcessContainer(container),
        ..ContainerRequest::new(command_line(argv))
    };
    let mut options = v1::SpawnExtendedOptions::default();
    options.stdio = v1::SpawnStdio::Inherit;
    let mut child = v1::spawn_with_extended_options(request, options).map_err(refusal)?;
    match child.wait() {
        Ok(v1::WaitResult::Exited(code)) => Ok(code),
        Ok(v1::WaitResult::TimedOut) => Err("sandbox_wait_failed: timed out".into()),
        Err(error) => Err(format!("sandbox_wait_failed: {error}")),
    }
}

fn refusal(error: v1::Error) -> String {
    let report = format!(
        "{} {} {:?}",
        error.message,
        error.native_code.as_deref().unwrap_or_default(),
        error.details
    )
    .to_ascii_lowercase();
    if OUT_OF_MEMORY.iter().any(|code| report.contains(code)) {
        return codex_omd_sandbox::MEMORY_LOW.into();
    }
    let code = if error.code == v1::ErrorCode::BackendUnavailable {
        "sandbox_unavailable"
    } else {
        "sandbox_launch_failed"
    };
    format!("{code}: {}", error.message)
}

fn environment() -> Result<Vec<(String, String)>, String> {
    std::env::vars_os()
        .filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"="))
        .map(|(name, value)| Ok((name.into_string()?, value.into_string()?)))
        .collect::<Result<_, OsString>>()
        .map_err(|_| "sandbox_environment_invalid: not Unicode".into())
}

/// Git starts hooks and filters through a shell that can't run in here, so where it can't write a repository it goes
/// without them. Elsewhere it fails instead: skipping the user's hooks or storing a raw file would be worse.
fn git_settings(policy: &Policy, environment: &mut Vec<(String, String)>) {
    let value = |name: &str| {
        environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    };
    let scratch = value("HOME").map(PathBuf::from);
    let read_only = policy.confine_files
        && policy
            .write
            .iter()
            .all(|path| Some(path) == scratch.as_ref());
    let mut settings = vec![("core.fsmonitor", "false")];
    if read_only {
        settings.extend([
            ("core.hooksPath", "/dev/null"),
            ("filter.lfs.clean", ""),
            ("filter.lfs.smudge", ""),
            ("filter.lfs.process", ""),
            ("filter.lfs.required", "false"),
        ]);
    }
    let first = value("GIT_CONFIG_COUNT")
        .and_then(|count| count.parse::<usize>().ok())
        .filter(|count| *count < 1024)
        .unwrap_or(0);
    environment.retain(|(name, _)| !name.eq_ignore_ascii_case("GIT_CONFIG_COUNT"));
    environment.push((
        "GIT_CONFIG_COUNT".into(),
        (first + settings.len()).to_string(),
    ));
    for (index, (name, value)) in settings.into_iter().enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{}", first + index), name.into()));
        environment.push((format!("GIT_CONFIG_VALUE_{}", first + index), value.into()));
    }
}

/// An empty folder where a write root has no `.git`. The program must not create one, whose hooks others would run, and
/// Git looks past an empty folder but stops at one it may not read. While a helper has it open, no other can remove it.
struct Placeholder {
    path: PathBuf,
    folder: Option<std::fs::File>,
}

impl Drop for Placeholder {
    fn drop(&mut self) {
        self.folder = None;
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn placeholders(policy: &Policy) -> Vec<Placeholder> {
    policy
        .read_only
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| name == ".git"))
        .filter_map(|path| {
            (0..10).find_map(|_| {
                let _ = std::fs::create_dir(path);
                let folder = std::fs::OpenOptions::new()
                    .access_mode(FILE_LIST_DIRECTORY)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(path)
                    .ok()?;
                let empty =
                    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none());
                Some(empty.then(|| Placeholder {
                    path: path.clone(),
                    folder: Some(folder),
                }))
            })?
        })
        .collect()
}

fn filesystem(policy: &Policy) -> Result<FilesystemPolicy, String> {
    let volumes = volumes();
    let everywhere = [PathBuf::from("/")];
    let (read, write) = if policy.confine_files {
        (policy.read.as_slice(), policy.write.as_slice())
    } else {
        ([].as_slice(), everywhere.as_slice())
    };
    let mut readonly = Vec::new();
    let mut denied = Vec::new();
    for path in read {
        grant(path, &volumes, &mut readonly);
    }
    if policy.full_read || !policy.confine_files {
        readonly.extend(volumes.iter().cloned());
    }
    let mut readwrite = Vec::new();
    for path in write {
        let mut roots = Vec::new();
        grant(path, &volumes, &mut roots);
        for root in roots {
            if root.parent().is_some() {
                readwrite.push(root);
            } else {
                readwrite.extend(folders(&root));
            }
        }
    }
    for path in &policy.read_only {
        if path.symlink_metadata().is_ok() {
            readonly.push(path.clone());
        } else {
            denied.extend(deniable(path));
        }
    }
    for path in &policy.protected {
        denied.extend(deniable(path));
        denied.extend(std::fs::canonicalize(path).ok().and_then(plain));
    }
    let denied = outermost(denied);
    if denied.len() > DENIED {
        return Err(format!(
            "sandbox_policy_invalid: {} denied paths, and only {DENIED} are possible",
            denied.len()
        ));
    }
    Ok(FilesystemPolicy {
        readwrite_paths: texts(&readwrite)?,
        readonly_paths: texts(&readonly)?,
        denied_paths: texts(&denied)?,
        ..Default::default()
    })
}

/// Adds a granted path, which `/` makes every volume. A missing one can't be granted.
fn grant(path: &Path, volumes: &[PathBuf], granted: &mut Vec<PathBuf>) {
    if path == Path::new("/") {
        granted.extend(volumes.iter().cloned());
    } else if path.symlink_metadata().is_ok() {
        granted.push(path.to_path_buf());
    }
}

/// Windows can only deny a path in a folder that exists, so a missing folder is denied in place of what it would hold.
fn deniable(path: &Path) -> Option<PathBuf> {
    let mut path = path;
    loop {
        let parent = path.parent()?;
        match std::fs::metadata(parent) {
            Ok(parent) => return parent.is_dir().then(|| path.to_path_buf()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => path = parent,
            Err(_) => return Some(path.to_path_buf()),
        }
    }
}

fn outermost(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let key = |path: &Path| {
        let mut key = path.to_string_lossy().replace('/', "\\").to_lowercase();
        key.push('\\');
        key
    };
    paths.sort_by_cached_key(|path| key(path));
    paths.dedup_by(|path, outer| key(path).starts_with(&key(outer)));
    paths
}

fn volumes() -> Vec<PathBuf> {
    // SAFETY: the call takes no arguments.
    let drives = unsafe { GetLogicalDrives() };
    (0..26_u8)
        .filter(|index| drives & (1 << index) != 0)
        .filter_map(|index| {
            let root = format!("{}:\\", char::from(b'A' + index));
            let name = root.encode_utf16().chain([0]).collect::<Vec<_>>();
            // SAFETY: the name ends in a NUL.
            let kind = unsafe { GetDriveTypeW(name.as_ptr()) };
            (matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
                && std::fs::read_dir(&root).is_ok())
            .then(|| root.into())
        })
        .collect()
}

/// A write grant on a volume's root reaches nothing inside it, so its folders are granted one by one.
fn folders(volume: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(volume)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn local_folder() -> Result<PathBuf, String> {
    let mut folder = std::ptr::null_mut();
    // SAFETY: success sets `folder` to text that ends in a NUL, copied before it is freed once.
    unsafe {
        let status =
            SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut folder);
        let path = (status == 0).then(|| {
            let length = (0..).take_while(|&index| *folder.add(index) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(folder, length)).into()
        });
        CoTaskMemFree(folder.cast());
        path.ok_or_else(|| format!("sandbox_unavailable: no profile folder ({status:#x})"))
    }
}

fn plain(path: PathBuf) -> Option<PathBuf> {
    let text = path.to_str()?;
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Some(rest.into()),
        Some(_) => None,
        None => Some(path),
    }
}

fn text(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(|path| path.replace('/', "\\"))
        .ok_or_else(|| "sandbox_policy_invalid: not Unicode".into())
}

fn texts(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    paths.iter().map(|path| text(path)).collect()
}

/// Quotes arguments the way Windows programs split them. The program's own name is always quoted.
fn command_line(argv: &[String]) -> String {
    let mut line = String::new();
    for (index, argument) in argv.iter().enumerate() {
        if index > 0 {
            line.push(' ');
            if !argument.is_empty() && !argument.contains([' ', '\t', '\n', '\x0b', '"']) {
                line.push_str(argument);
                continue;
            }
        }
        line.push('"');
        let mut slashes = 0;
        for character in argument.chars() {
            if character == '"' {
                line.push_str(&"\\".repeat(slashes + 1));
            }
            slashes = if character == '\\' { slashes + 1 } else { 0 };
            line.push(character);
        }
        line.push_str(&"\\".repeat(slashes));
        line.push('"');
    }
    line
}
