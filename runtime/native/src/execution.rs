use super::*;
use codex_core::exec::ExecCapturePolicy;
use codex_core::exec::ExecExpiration;
use codex_core::exec::ExecParams;
use codex_core::exec::process_exec_tool_call;
use codex_features::Feature;
use codex_omd::Snapshot;
use codex_protocol::config_types::ShellEnvironmentPolicyInherit;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::PermissionProfileSnapshot;
use codex_protocol::models::SandboxPermissions;
use codex_protocol::permissions::FileSystemAccessMode as Access;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry as Entry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::Op;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

fn error(e: impl ToString) -> String {
    e.to_string()
}

pub(super) struct Child {
    pub(super) thread: Arc<codex_core::CodexThread>,
    pub(super) task: Arc<Task>,
    pub(super) owner: String,
    pub(super) active: bool,
    pub(super) runtime: tokio::runtime::Handle,
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.active {
            stop_dropped(
                &self.runtime,
                self.thread.clone(),
                self.task.clone(),
                self.owner.clone(),
                false,
                None,
                (),
            );
        }
    }
}

pub(super) async fn shutdown(
    thread: &codex_core::CodexThread,
) -> Result<codex_protocol::error::Result<()>, tokio::time::error::Elapsed> {
    let _ = thread.submit(Op::CleanBackgroundTerminals).await;
    tokio::time::timeout(Duration::from_secs(5), thread.shutdown_and_wait()).await
}

/// Interrupts and shuts down a worker's thread, then stops the worker and, with `discard`, drops its unconsumed result.
pub(super) async fn stop_worker(
    thread: &codex_core::CodexThread,
    task: &Task,
    worker: &str,
    discard: bool,
) {
    let _ = thread.submit(Op::Interrupt).await;
    let _ = shutdown(thread).await;
    let _ = task.finish_worker(worker);
    if discard {
        let _ = task.discard_worker_result(worker);
    }
}

/// `stop_worker` for `Drop`, on the runtime that owns the thread: awaits `job` first and returns `keep` after shutdown.
pub(super) fn stop_dropped<K: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    thread: Arc<codex_core::CodexThread>,
    task: Arc<Task>,
    worker: String,
    discard: bool,
    job: Option<tokio::task::JoinHandle<()>>,
    keep: K,
) -> tokio::task::JoinHandle<K> {
    owned_shutdown(
        runtime,
        job,
        async move {
            stop_worker(&thread, &task, &worker, discard).await;
        },
        keep,
    )
}

fn owned_shutdown<K: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    job: Option<tokio::task::JoinHandle<()>>,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
    keep: K,
) -> tokio::task::JoinHandle<K> {
    runtime.spawn(async move {
        if let Some(job) = job {
            let _ = job.await;
        }
        stop.await;
        keep
    })
}

/// Codex takes the root for the working folder's volume. Here it is every volume, so the ones either policy names are added.
#[cfg(windows)]
fn with_volumes(
    policy: &FileSystemSandboxPolicy,
    other: &FileSystemSandboxPolicy,
) -> FileSystemSandboxPolicy {
    let root = FileSystemPath::Special {
        value: FileSystemSpecialPath::Root,
    };
    let named = policy.entries.iter().chain(&other.entries);
    let mut policy = policy.clone();
    let Some(access) = policy
        .entries
        .iter()
        .find(|entry| entry.path == root)
        .map(|entry| entry.access)
    else {
        return policy;
    };
    for entry in named {
        let FileSystemPath::Path { path } = &entry.path else {
            continue;
        };
        let volume = path
            .to_abs_path()
            .ok()
            .and_then(|path| {
                AbsolutePathBuf::from_absolute_path_checked(path.ancestors().last()?).ok()
            })
            .map(|volume| FileSystemPath::Path {
                path: PathUri::from_abs_path(&volume),
            });
        if let Some(volume) = volume
            && !policy.entries.iter().any(|entry| entry.path == volume)
        {
            policy.entries.push(Entry::new(volume, access));
        }
    }
    policy
}

/// The volume an entry denies as a whole. The intersection adds such entries itself, and they would hide the folders granted below them.
#[cfg(windows)]
fn denied_volume(entry: &Entry) -> Option<String> {
    let FileSystemPath::Path { path } = &entry.path else {
        return None;
    };
    let path = path.to_abs_path().ok()?;
    (entry.access == Access::Deny && path.parent().is_none())
        .then(|| path.display().to_string().to_ascii_lowercase())
}

pub(super) fn intersect(
    parent: &PermissionProfile,
    requested: &PermissionProfile,
    cwd: &Path,
) -> Result<PermissionProfile, String> {
    if matches!(parent, PermissionProfile::External { .. })
        || matches!(requested, PermissionProfile::External { .. })
    {
        return Err("external sandbox authority is not supported".into());
    }
    let policies = [
        parent.file_system_sandbox_policy(),
        requested.file_system_sandbox_policy(),
    ];
    #[cfg(windows)]
    let denied: Vec<_> = policies
        .iter()
        .flat_map(|policy| policy.entries.iter().filter_map(denied_volume))
        .collect();
    #[cfg(windows)]
    let policies = [
        with_volumes(&policies[0], &policies[1]),
        with_volumes(&policies[1], &policies[0]),
    ];
    if policies.iter().flat_map(|p| &p.entries).any(|e| {
        matches!(
            e.path,
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal
            }
        ) && e.access != Access::Read
    }) {
        return Err("non-read platform-default permissions are unsupported".into());
    }
    let minimal = policies.iter().all(|p| {
        p.has_full_disk_read_access()
            || p.include_platform_defaults()
            || p.can_read_local_path_with_cwd(cwd.ancestors().last().unwrap_or(cwd), cwd)
    });
    let stripped: Vec<_> = policies
        .into_iter()
        .zip([parent, requested])
        .map(|(mut policy, profile)| {
            policy.entries.retain(|entry| {
                !matches!(
                    entry.path,
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::Minimal
                    }
                )
            });
            PermissionProfile::from_runtime_permissions(&policy, profile.network_sandbox_policy())
        })
        .collect();
    let result =
        codex_protocol::intersect_effective_permission_profiles(&stripped[0], &stripped[1], cwd)
            .map_err(error)?;
    let mut filesystem = result.file_system_sandbox_policy();
    #[cfg(windows)]
    if !crate::sandbox::reads_every_volume(&filesystem) {
        filesystem
            .entries
            .retain(|entry| denied_volume(entry).is_none_or(|volume| denied.contains(&volume)));
    }
    if minimal && !filesystem.has_full_disk_read_access() {
        filesystem.entries.push(Entry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            Access::Read,
        ));
    }
    Ok(PermissionProfile::from_runtime_permissions(
        &filesystem,
        result.network_sandbox_policy(),
    ))
}

pub(super) fn isolated(
    parent: &Config,
    root: &Path,
    reads: &[PathBuf],
    denied: &[PathBuf],
    writable: bool,
) -> Result<Config, String> {
    let cwd = AbsolutePathBuf::from_absolute_path_checked(root).map_err(error)?;
    let mut entries = vec![Entry::new(
        FileSystemPath::Path {
            path: PathUri::from_abs_path(&cwd),
        },
        if writable {
            Access::Write
        } else {
            Access::Read
        },
    )];
    entries.push(Entry::new(
        FileSystemPath::Special {
            value: FileSystemSpecialPath::Minimal,
        },
        Access::Read,
    ));
    let metadata = root
        .parent()
        .map(|p| p.join("depot/.git"))
        .filter(|p| p.is_dir());
    let system_reads = [
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
        "/Library/Developer/CommandLineTools/usr",
    ]
    .into_iter()
    .map(PathBuf::from)
    .chain(git().parent().map(Path::to_path_buf))
    .filter(|p| p.is_absolute() && p.exists());
    let allowed_reads: Vec<_> = reads
        .iter()
        .cloned()
        .chain(metadata)
        .chain(system_reads)
        .collect();
    for path in &allowed_reads {
        let path = AbsolutePathBuf::from_absolute_path_checked(path).map_err(error)?;
        entries.push(Entry::new(
            FileSystemPath::Path {
                path: PathUri::from_abs_path(&path),
            },
            Access::Read,
        ));
    }
    for path in denied
        .iter()
        .map(PathBuf::as_path)
        .chain(std::iter::once(parent.codex_home.as_path()))
    {
        let path = AbsolutePathBuf::from_absolute_path_checked(path).map_err(error)?;
        entries.push(Entry::new(
            FileSystemPath::Path {
                path: PathUri::from_abs_path(&path),
            },
            Access::Deny,
        ));
    }
    let requested = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(entries),
        NetworkSandboxPolicy::Restricted,
    );
    let profile = intersect(
        &parent.permissions.effective_permission_profile(),
        &requested,
        parent.cwd.as_path(),
    )?;
    let mut config = parent.clone();
    config.cwd = cwd.clone();
    config.workspace_roots = vec![cwd.clone()];
    config.base_instructions = None;
    config.base_instructions_provenance = None;
    config
        .permissions
        .set_permission_profile_from_session_snapshot(PermissionProfileSnapshot::legacy(profile))
        .map_err(error)?;
    config.permissions.set_workspace_roots(vec![cwd]);
    config
        .permissions
        .approval_policy
        .set(AskForApproval::Never)
        .map_err(error)?;
    config.permissions.shell_environment_policy.inherit = ShellEnvironmentPolicyInherit::None;
    let (system, separator) = if cfg!(windows) {
        (std::env::var("PATH").unwrap_or_default(), ";")
    } else {
        ("/usr/bin:/bin:/usr/sbin:/sbin".to_owned(), ":")
    };
    let path = reads
        .iter()
        .filter(|p| p.is_file())
        .filter_map(|p| p.parent())
        .map(|p| p.display().to_string())
        .chain([system])
        .collect::<Vec<_>>()
        .join(separator);
    config.permissions.shell_environment_policy.r#set = HashMap::from([
        ("PATH".into(), path),
        ("HOME".into(), root.display().to_string()),
        ("TMPDIR".into(), root.join(".omd-tmp").display().to_string()),
        ("LANG".into(), LANG.into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
    ]);
    #[cfg(windows)]
    config.permissions.shell_environment_policy.r#set.extend(
        codex_omd::SANDBOX_ENVIRONMENT
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .chain(
                codex_omd::HOME_NAMES
                    .iter()
                    .map(|name| ((*name).to_owned(), root.display().to_string())),
            ),
    );
    config.permissions.shell_environment_policy.use_profile = false;
    config.permissions.file_system_helper_sandbox = true;
    config.mcp_servers.set(HashMap::new()).map_err(error)?;
    config.agent_max_depth = 0;
    config.agent_max_threads = Some(1);
    for feature in config.features.enabled_features() {
        if !matches!(
            feature,
            Feature::ShellTool | Feature::UnifiedExec | Feature::CodexHooks
        ) {
            config.features.disable(feature).map_err(error)?;
        }
    }
    config
        .features
        .enable(Feature::SkipHostSkillDiscovery)
        .map_err(error)?;
    config.include_skill_instructions = false;
    Ok(config)
}

const ONE_SHOT: Duration = Duration::from_secs(300);
#[cfg(target_os = "macos")]
const LANG: &str = "en_US.UTF-8";
#[cfg(not(target_os = "macos"))]
const LANG: &str = "C.UTF-8";

#[cfg(target_os = "macos")]
fn git() -> PathBuf {
    PathBuf::from("/Library/Developer/CommandLineTools/usr/bin/git")
}

#[cfg(windows)]
fn git() -> PathBuf {
    codex_omd::system_command("git").map_or_else(
        |_| PathBuf::from("git"),
        |command| command.get_program().into(),
    )
}

#[cfg(not(any(target_os = "macos", windows)))]
fn git() -> PathBuf {
    let system = Path::new("/usr/bin/git");
    std::iter::once(system.to_path_buf())
        .chain(
            std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("git")),
        )
        .find_map(|path| {
            codex_omd::canonical(&path)
                .ok()
                .filter(|path| path.is_file())
        })
        .unwrap_or_else(|| system.to_path_buf())
}

#[cfg(any(target_os = "linux", windows))]
pub(super) fn sandboxed_argv(
    config: &Config,
    argv: Vec<String>,
    scratch: bool,
) -> Result<Vec<String>, String> {
    let profile = config.permissions.effective_permission_profile();
    let network = if profile.network_sandbox_policy().is_enabled() {
        codex_omd_sandbox::Network::All
    } else {
        codex_omd_sandbox::Network::None
    };
    let mut policy = crate::sandbox::helper_policy(
        &profile.file_system_sandbox_policy(),
        config.cwd.as_path(),
        &[],
        network,
    )?;
    let named: Vec<PathBuf> = policy
        .write
        .iter()
        .filter(|path| path.is_file())
        .cloned()
        .collect();
    policy.protected.retain(|path| !named.contains(path));
    #[cfg(windows)]
    if scratch {
        return Err("service_sandbox_unavailable".into());
    }
    #[cfg(target_os = "linux")]
    if scratch {
        let scratch: Vec<PathBuf> = crate::sandbox::PROCESS_SCRATCH
            .iter()
            .filter_map(|path| codex_omd::canonical(Path::new(path)).ok())
            .collect();
        let carved: Vec<PathBuf> = policy
            .read
            .iter()
            .filter(|path| {
                let path = codex_omd::canonical(path).unwrap_or_else(|_| path.to_path_buf());
                !named.contains(&path) && scratch.iter().any(|root| path.starts_with(root))
            })
            .cloned()
            .collect();
        policy.read_only.extend(carved);
        policy.write.extend(scratch);
    }
    crate::sandbox::helper_argv(&policy, argv)
}

pub(super) async fn command(
    task: &Task,
    output_bytes: usize,
    config: &Config,
    argv: Vec<String>,
    limit: Duration,
    scratch: bool,
) -> Result<Value, String> {
    task.check_active().map_err(error)?;
    let remaining = task.remaining().map_err(error)?.0;
    if remaining.is_zero() {
        return Err("task deadline exceeded".into());
    }
    if !cfg!(any(target_os = "macos", target_os = "linux", windows)) {
        return Err("service_sandbox_unavailable".into());
    }
    #[cfg(any(target_os = "linux", windows))]
    let (command, profile) = (
        sandboxed_argv(config, argv.clone(), scratch)?,
        PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::unrestricted(),
            NetworkSandboxPolicy::Enabled,
        ),
    );
    #[cfg(not(any(target_os = "linux", windows)))]
    let (command, profile) = {
        let _ = scratch;
        (
            argv.clone(),
            config.permissions.effective_permission_profile(),
        )
    };
    let result = process_exec_tool_call(
        ExecParams {
            command,
            cwd: config.cwd.clone(),
            expiration: ExecExpiration::Timeout(remaining.min(limit)),
            capture_policy: ExecCapturePolicy::Controlled {
                max_bytes: output_bytes.saturating_mul(4).saturating_add(65536),
            },
            env: config.permissions.shell_environment_policy.r#set.clone(),
            network: None,
            network_environment_id: None,
            sandbox_permissions: SandboxPermissions::UseDefault,
            windows_sandbox_level: WindowsSandboxLevel::Disabled,
            justification: None,
            arg0: None,
            file_system_helper_sandbox: cfg!(target_os = "macos")
                && config.permissions.file_system_helper_sandbox,
        },
        &profile,
        &config.cwd,
        config.permissions.workspace_roots(),
        &config.codex_linux_sandbox_exe,
        &config.codex_self_exe,
        false,
        None,
    )
    .await
    .map_err(error)?;
    if let Some(error) = codex_omd::launch_refused(Some(result.exit_code), &result.stderr.text) {
        return Err(error);
    }
    Ok(
        json!({"argv": argv, "exit_code": result.exit_code, "stdout": result.stdout.text, "stdout_truncated": result.stdout.truncated_after_lines.is_some() || result.stdout.text.len() >= output_bytes.saturating_mul(4).saturating_add(65536), "stderr": result.stderr.text, "timed_out": result.timed_out, "wall_seconds": result.duration.as_secs_f64()}),
    )
}

pub(super) async fn all_paths(
    task: &Task,
    output_bytes: usize,
    config: &Config,
) -> Result<BTreeSet<String>, String> {
    let output = command(
        task,
        output_bytes,
        config,
        vec![
            git().display().to_string(),
            "-c".into(),
            "core.fsmonitor=false".into(),
            "-c".into(),
            "core.hooksPath=/dev/null".into(),
            "ls-files".into(),
            "--cached".into(),
            "--others".into(),
            "--exclude-standard".into(),
            "-z".into(),
        ],
        ONE_SHOT,
        false,
    )
    .await?;
    if output["exit_code"] != 0 || output["stdout_truncated"] != false {
        return Err(format!(
            "candidate path enumeration failed or truncated: {output}"
        ));
    }
    let names = output["stdout"]
        .as_str()
        .ok_or("candidate path list missing")?;
    if !names.is_empty() && !names.ends_with('\0') {
        return Err("incomplete candidate path list".into());
    }
    Ok(names
        .split('\0')
        .filter(|p| !p.is_empty() && !p.starts_with(".omd-tmp/"))
        .map(str::to_owned)
        .collect())
}

pub(super) struct ParentState {
    untracked: BTreeSet<String>,
    tracked: BTreeSet<String>,
    paths: BTreeSet<String>,
    pub(super) current: Snapshot,
}

impl ParentState {
    pub(super) fn capture(
        host: &Host,
        candidate_paths: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        let untracked = host.config.approved_untracked.iter().cloned().collect();
        let tracked = codex_omd::tracked_paths(&host.repository, &untracked).map_err(error)?;
        let mut paths = tracked.clone();
        paths.extend(candidate_paths);
        let current = Snapshot::capture_tree(&host.repository, &paths, host.config.snapshot_bytes)
            .map_err(error)?;
        Ok(Self {
            untracked,
            tracked,
            paths,
            current,
        })
    }

    pub(super) fn matches(&self, host: &Host, expected: &Snapshot) -> Result<bool, String> {
        Ok(
            codex_omd::tracked_paths(&host.repository, &self.untracked).map_err(error)?
                == self.tracked
                && Snapshot::capture_tree(
                    &host.repository,
                    &self.paths,
                    host.config.snapshot_bytes,
                )
                .map_err(error)?
                    == *expected,
        )
    }
}

pub(super) async fn apply_candidate(
    host: &Host,
    task: &Task,
    parent: &Config,
    denied: &[PathBuf],
    directory: &Path,
    state: &ParentState,
    candidate: &Snapshot,
) -> Result<Value, String> {
    let bytes = host.config.snapshot_bytes;
    if !state.matches(host, &state.current)? {
        return Err("parent changed after candidate checks/review; integration refused".into());
    }
    let delta = directory.join("delta");
    std::fs::create_dir(&delta).map_err(error)?;
    state
        .current
        .write_new(&delta.join("a"), bytes)
        .map_err(error)?;
    candidate
        .write_new(&delta.join("b"), bytes)
        .map_err(error)?;
    let program = git().display().to_string();
    let git = |args: &[&str]| {
        [program.as_str(), "-c", "core.fsmonitor=false"]
            .iter()
            .chain(args)
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<String>>()
    };
    let diff = command(
        task,
        bytes,
        &isolated(parent, &delta, &[], denied, true)?,
        git(&[
            "diff",
            "--no-index",
            "--binary",
            "--no-ext-diff",
            "--no-textconv",
            "--output=candidate.patch",
            "--",
            "a",
            "b",
        ]),
        ONE_SHOT,
        false,
    )
    .await?;
    let patch = delta.join("candidate.patch");
    if diff["exit_code"] != 1 || !patch.is_file() {
        return Err("candidate diff failed".into());
    }
    task.check_active().map_err(error)?;
    if !state.matches(host, &state.current)? {
        return Err("parent changed immediately before apply; integration refused".into());
    }
    command(
        task,
        bytes,
        &isolated(parent, &host.repository, &[], denied, true)?,
        git(&["apply", "-p2", "--binary", &patch.display().to_string()]),
        ONE_SHOT,
        false,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_programs::EVAL;
    use crate::test_programs::PROGRAM;
    use crate::test_programs::script;

    fn program() -> String {
        let access = codex_omd::ModOsAccess {
            programs: vec![PROGRAM.into()],
            network: false,
        };
        codex_omd::host::unrestricted_program(&access, PROGRAM, Path::new("."))
            .unwrap()
            .display()
            .to_string()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn only_provider_services_write_the_shared_temporary_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let parent = codex_core::config::ConfigBuilder::default()
            .codex_home(root.join("codex"))
            .loader_overrides(
                codex_core::config::LoaderOverrides::without_managed_config_for_tests(),
            )
            .build()
            .await
            .unwrap();
        let config = isolated(&parent, &root, &[], &[], false).unwrap();
        let writes_tmp = |scratch| {
            let argv = sandboxed_argv(&config, vec!["/bin/true".into()], scratch).unwrap();
            let policy: codex_omd_sandbox::Policy = serde_json::from_str(&argv[2]).unwrap();
            policy.write.contains(&PathBuf::from("/tmp"))
        };
        assert!(!writes_tmp(false));
        assert!(writes_tmp(true));
    }

    #[test]
    fn isolated_commands_keep_platform_reads_without_reopening_parent_denials() {
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let path = AbsolutePathBuf::from_absolute_path_checked(&root).unwrap();
        let denied = root.join("private");
        let outside = tempfile::tempdir().unwrap();
        let outside_file = codex_omd::canonical(outside.path()).unwrap().join("source");
        std::fs::write(&outside_file, "parent-source").unwrap();
        std::fs::create_dir(&denied).unwrap();
        let denial = Entry::new(
            FileSystemPath::Path {
                path: PathUri::from_host_native_path(&denied).unwrap(),
            },
            Access::Deny,
        );
        let parent = PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::restricted(vec![
                Entry::new(
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::Root,
                    },
                    Access::Read,
                ),
                Entry::new(
                    FileSystemPath::Path {
                        path: path.clone().into(),
                    },
                    Access::Write,
                ),
                denial.clone(),
            ]),
            NetworkSandboxPolicy::Restricted,
        );
        let requested = PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::restricted(vec![
                Entry::new(
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::Minimal,
                    },
                    Access::Read,
                ),
                Entry::new(FileSystemPath::Path { path: path.into() }, Access::Write),
            ]),
            NetworkSandboxPolicy::Restricted,
        );
        let policy = intersect(&parent, &requested, &root)
            .unwrap()
            .file_system_sandbox_policy();
        assert!(policy.include_platform_defaults());
        assert!(policy.entries.contains(&denial));
        assert!(!policy.can_read_local_path_with_cwd(&denied, &root));
        let output = crate::generic_host::sandboxed_command(
            &policy,
            &root,
            &[],
            vec![
                program(),
                EVAL.into(),
                script(
                    "if cat \"$0\"; then exit 19; fi; printf sandbox-ok",
                    "try { require('fs').readFileSync(process.argv[1]); process.exit(19) } catch { process.stdout.write('sandbox-ok') }",
                )
                .into(),
                outside_file.display().to_string(),
            ],
            &codex_omd::host::ExecAccess {
                write: true,
                loopback: false,
                unix_sockets: &[],
                scratch: &root,
            },
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"sandbox-ok");
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_stays_denied_only_when_a_policy_denies_it() {
        let named = |path: &str, access| {
            Entry::new(
                FileSystemPath::Path {
                    path: PathUri::from_host_native_path(path).unwrap(),
                },
                access,
            )
        };
        let everything = Entry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            Access::Read,
        );
        let cwd = Path::new(r"C:\repo");
        let inside = Path::new(r"D:\tools\node.exe");
        let both = |parent: Vec<Entry>, requested: Vec<Entry>| {
            let [parent, requested] = [parent, requested].map(|entries| {
                PermissionProfile::from_runtime_permissions(
                    &FileSystemSandboxPolicy::restricted(entries),
                    NetworkSandboxPolicy::Restricted,
                )
            });
            [
                intersect(&parent, &requested, cwd),
                intersect(&requested, &parent, cwd),
            ]
            .map(|profile| profile.unwrap().file_system_sandbox_policy())
        };
        let tools = named(r"D:\tools", Access::Read);
        for policy in both(vec![everything.clone()], vec![tools.clone()]) {
            assert!(policy.can_read_local_path_with_cwd(inside, cwd));
            assert!(!policy.can_read_local_path_with_cwd(Path::new(r"D:\other"), cwd));
            assert!(
                !policy
                    .entries
                    .iter()
                    .any(|entry| entry.access == Access::Deny)
            );
        }
        for drive in [r"D:\", r"d:\"] {
            let parent = vec![everything.clone(), named(drive, Access::Deny)];
            for requested in [vec![tools.clone()], vec![everything.clone(), tools.clone()]] {
                for policy in both(parent.clone(), requested) {
                    assert!(
                        !policy.can_read_local_path_with_cwd(inside, cwd),
                        "{policy:?}"
                    );
                    assert!(
                        policy
                            .entries
                            .iter()
                            .any(|entry| denied_volume(entry).is_some())
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn credentials_below_the_home_stay_unreadable_to_sandboxed_commands() {
        const HOME: &str = "OMD_TEST_CREDENTIAL_HOME";
        let Some(home) = std::env::var_os(HOME).map(PathBuf::from) else {
            // The host finds the home in its environment, so the check runs in its own process.
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "execution::tests::credentials_below_the_home_stay_unreadable_to_sandboxed_commands",
                ])
                .env("HOME", &home)
                .env(HOME, &home)
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("XDG_DATA_HOME")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            return;
        };
        let denied = [
            ".netrc",
            ".npmrc",
            ".ssh/id_ed25519",
            ".git-credentials",
            ".config/git/credentials",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".composer/auth.json",
            ".config/composer/auth.json",
            ".gem/credentials",
            ".local/share/gem/credentials",
            ".pypirc",
            ".my.cnf",
            ".mylogin.cnf",
            ".pgpass",
            ".terraform.d/credentials.tfrc.json",
            ".vault-token",
            ".gemini/oauth_creds.json",
            ".azure/msal_token_cache.json",
            ".config/github-copilot/apps.json",
            ".config/glab-cli/config.yml",
            ".config/hub",
            ".local/share/opencode/opencode.db",
        ];
        let readable = [
            ".cargo/config.toml",
            ".composer/config.json",
            ".config/git/config",
            ".gemini/settings.json",
            ".terraform.d/plugin-cache/provider",
        ];
        for name in denied.iter().chain(&readable) {
            let path = home.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "content").unwrap();
        }
        let repository = home.join("repo");
        std::fs::create_dir(&repository).unwrap();
        let mut argv = vec![
            "/bin/sh".to_owned(),
            "-c".into(),
            "for path do if cat \"$path\" >/dev/null 2>&1; then echo \"$path\"; fi; done".into(),
            "check".into(),
        ];
        argv.extend(
            denied
                .iter()
                .chain(&readable)
                .map(|name| home.join(name).display().to_string()),
        );
        let output = crate::generic_host::sandboxed_command(
            &FileSystemSandboxPolicy::unrestricted(),
            &repository,
            &[],
            argv,
            &codex_omd::host::ExecAccess {
                write: false,
                loopback: false,
                unix_sockets: &[],
                scratch: &repository,
            },
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        let expected = readable.map(|name| home.join(name).display().to_string());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn protected_host_paths_stay_unreadable_even_under_an_unrestricted_session() {
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let repository = root.join("repo");
        let protected = root.join("omd-data");
        std::fs::create_dir(&repository).unwrap();
        std::fs::create_dir(&protected).unwrap();
        std::fs::write(protected.join("secret"), "host-only").unwrap();
        let output = crate::generic_host::sandboxed_command(
            &FileSystemSandboxPolicy::unrestricted(),
            &repository,
            std::slice::from_ref(&protected),
            vec![
                program(),
                EVAL.into(),
                script(
                    "if cat \"$0\"; then exit 19; fi; printf sandbox-ok",
                    "try { require('fs').readFileSync(process.argv[1]); process.exit(19) } catch { process.stdout.write('sandbox-ok') }",
                )
                .into(),
                protected.join("secret").display().to_string(),
            ],
            &codex_omd::host::ExecAccess {
                write: false,
                loopback: false,
                unix_sockets: &[],
                scratch: &repository,
            },
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"sandbox-ok");
    }

    #[cfg(unix)]
    #[test]
    fn sandboxed_commands_reach_only_granted_unix_sockets() {
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let socket = root.join("integration.sock");
        let scratch = root.join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        for granted in [false, true] {
            let sockets = if granted {
                vec![socket.clone()]
            } else {
                Vec::new()
            };
            let status = crate::generic_host::sandboxed_command(
                &FileSystemSandboxPolicy::unrestricted(),
                &root,
                &[],
                vec![
                    "/usr/bin/perl".into(),
                    "-MIO::Socket::UNIX".into(),
                    "-e".into(),
                    "exit !IO::Socket::UNIX->new(Peer => shift)".into(),
                    socket.display().to_string(),
                ],
                &codex_omd::host::ExecAccess {
                    write: false,
                    loopback: false,
                    unix_sockets: &sockets,
                    scratch: &scratch,
                },
            )
            .unwrap()
            .status()
            .unwrap();
            assert_eq!(status.success(), granted);
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn owned_shutdown_finishes_after_its_waiter_is_cancelled() {
        let resource = tempfile::tempdir().unwrap();
        let path = resource.path().to_path_buf();
        let (release_job, wait_job) = std::sync::mpsc::channel();
        let (job_started, job_start) = tokio::sync::oneshot::channel();
        let job = tokio::task::spawn_blocking(move || {
            job_started.send(()).unwrap();
            let _ = wait_job.recv();
        });
        job_start.await.unwrap();
        job.abort();
        let (stop_started, mut stop_start) = tokio::sync::oneshot::channel();
        let (release_stop, wait_stop) = tokio::sync::oneshot::channel();
        let (stopped, stop_done) = tokio::sync::oneshot::channel();
        let cleanup = owned_shutdown(
            &tokio::runtime::Handle::current(),
            Some(job),
            async move {
                stop_started.send(()).unwrap();
                wait_stop.await.unwrap();
                stopped.send(()).unwrap();
            },
            resource,
        );
        let waiter = tokio::spawn(cleanup);
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(path.exists());
        assert!(stop_start.try_recv().is_err());
        release_job.send(()).unwrap();
        stop_start.await.unwrap();
        assert!(path.exists());
        release_stop.send(()).unwrap();
        stop_done.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
