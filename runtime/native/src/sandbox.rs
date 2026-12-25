use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxKind;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

pub fn read_policy(
    policy: &FileSystemSandboxPolicy,
    scratch: &Path,
) -> Result<FileSystemSandboxPolicy, String> {
    if policy.kind == FileSystemSandboxKind::ExternalSandbox {
        return Err("managed_process_requires_native_sandbox".into());
    }
    let mut result = if policy.kind == FileSystemSandboxKind::Unrestricted {
        FileSystemSandboxPolicy::read_only()
    } else {
        FileSystemSandboxPolicy::restricted(
            policy
                .entries
                .iter()
                .cloned()
                .map(|mut entry| {
                    if entry.access == FileSystemAccessMode::Write {
                        entry.access = FileSystemAccessMode::Read;
                    }
                    entry
                })
                .collect(),
        )
    };
    with_scratch(&mut result, scratch)?;
    Ok(result)
}

pub fn with_scratch(policy: &mut FileSystemSandboxPolicy, scratch: &Path) -> Result<(), String> {
    let path =
        AbsolutePathBuf::from_absolute_path_checked(scratch).map_err(|error| error.to_string())?;
    policy.entries.push(FileSystemSandboxEntry::new(
        FileSystemPath::Path { path: path.into() },
        FileSystemAccessMode::Write,
    ));
    Ok(())
}

/// Files that systemd-resolved, WSL or container runtimes link out of `/etc`, so name resolution works under a read policy.
#[cfg(target_os = "linux")]
const LINKED_PLATFORM_FILES: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/localtime",
    "/etc/gai.conf",
];

#[cfg(target_os = "linux")]
const PLATFORM_READS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/proc",
    "/nix/store",
];

#[cfg(target_os = "linux")]
pub fn linux_policy(
    policy: &FileSystemSandboxPolicy,
    cwd: &Path,
    protected: &[PathBuf],
    network: codex_omd_sandbox::Network,
) -> Result<codex_omd_sandbox::Policy, String> {
    if policy.kind == FileSystemSandboxKind::ExternalSandbox {
        return Err("exec_requires_native_sandbox".into());
    }
    let full_read = policy.has_full_disk_read_access();
    let mut read: Vec<PathBuf> = Vec::new();
    if !full_read {
        read.extend(
            policy
                .get_readable_roots_with_cwd(cwd)
                .into_iter()
                .map(AbsolutePathBuf::into_path_buf),
        );
        if policy.include_platform_defaults() {
            read.extend(PLATFORM_READS.iter().map(PathBuf::from));
            read.extend(
                LINKED_PLATFORM_FILES
                    .iter()
                    .filter_map(|path| Path::new(path).canonicalize().ok())
                    .filter(|target| !PLATFORM_READS.iter().any(|root| target.starts_with(root))),
            );
        }
    }
    let mut write = Vec::new();
    let mut read_only = Vec::new();
    if policy.has_full_disk_write_access() {
        write.push(PathBuf::from("/"));
    } else {
        for root in policy.get_writable_roots_with_cwd(cwd) {
            write.push(root.root.into_path_buf());
            read_only.extend(
                root.read_only_subpaths
                    .into_iter()
                    .map(AbsolutePathBuf::into_path_buf),
            );
        }
    }
    let mut protected = codex_omd::host::protected_paths(protected)?;
    protected.extend(
        policy
            .get_unreadable_roots_with_cwd(cwd)
            .into_iter()
            .map(AbsolutePathBuf::into_path_buf),
    );
    protected.extend(
        codex_linux_sandbox::expand_unreadable_globs(
            &policy.get_unreadable_globs_with_cwd(cwd),
            cwd,
            None,
        )
        .map_err(|error| format!("sandbox_policy_invalid: {error}"))?
        .into_iter()
        .map(AbsolutePathBuf::into_path_buf),
    );
    Ok(codex_omd_sandbox::Policy {
        confine_files: true,
        full_read,
        read,
        write,
        read_only,
        protected,
        network,
        container_boundary: codex_omd_sandbox::container_boundary(),
        directories: codex_omd::host::credential_directories()?,
        ..codex_omd_sandbox::Policy::default()
    })
}

/// The shared temporary directories upstream's macOS process profile lets a provider service write.
#[cfg(target_os = "linux")]
pub const PROCESS_SCRATCH: &[&str] = &["/tmp", "/var/tmp"];

#[cfg(target_os = "linux")]
pub fn linux_argv(
    policy: &codex_omd_sandbox::Policy,
    argv: Vec<String>,
) -> Result<Vec<String>, String> {
    if !policy.container_boundary {
        codex_omd_sandbox::probe()?;
    }
    codex_omd_sandbox::Policy {
        locks: codex_omd::host::sandbox_locks(),
        ..policy.clone()
    }
    .wrap(&codex_omd_sandbox::helper()?, argv)
}
