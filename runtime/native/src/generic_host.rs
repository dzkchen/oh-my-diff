use crate::workspace_operations::WorkspaceAuthority;
#[cfg(target_os = "macos")]
use codex_network_proxy::ManagedNetworkSandboxContext;
use codex_omd::data_store::Origin;
use codex_omd::host::Authority;
use codex_omd::host::Caller;
use codex_omd::host::ExecAccess;
use codex_omd::host::Host;
#[cfg(target_os = "macos")]
use codex_protocol::permissions::NetworkSandboxPolicy;
use serde_json::Value;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

pub(crate) struct NativeAuthority<'a> {
    pub workspace: &'a WorkspaceAuthority,
    pub protected: Vec<PathBuf>,
}

impl Authority for NativeAuthority<'_> {
    fn repository(&self) -> &Path {
        &self.workspace.repository
    }

    fn readable(&self, path: &Path) -> bool {
        !self.protected.iter().any(|root| path.starts_with(root)) && self.workspace.readable(path)
    }

    fn writable(&self, path: &Path) -> bool {
        !self.protected.iter().any(|root| path.starts_with(root)) && self.workspace.writable(path)
    }

    fn program_writable(&self, path: &Path) -> bool {
        self.workspace
            .policy
            .can_write_local_path_with_cwd(path, &self.workspace.repository)
    }

    fn command(&self, argv: Vec<String>, access: &ExecAccess<'_>) -> Result<Command, String> {
        sandboxed_command(
            &self.workspace.policy,
            &self.workspace.repository,
            &self.protected,
            argv,
            access,
        )
    }

    fn protected(&self) -> &[PathBuf] {
        &self.protected
    }
}

pub fn sandboxed_command(
    policy: &codex_protocol::permissions::FileSystemSandboxPolicy,
    repository: &Path,
    protected: &[PathBuf],
    argv: Vec<String>,
    access: &ExecAccess<'_>,
) -> Result<Command, String> {
    #[cfg(target_os = "macos")]
    {
        use codex_protocol::models::PermissionProfile;
        use codex_sandboxing::SandboxManager;
        use codex_sandboxing::seatbelt::MACOS_PATH_TO_SEATBELT_EXECUTABLE;
        let scope = scope(policy, access)?;
        let managed = access.loopback || !access.unix_sockets.is_empty();
        let network = managed.then(|| ManagedNetworkSandboxContext {
            allow_local_binding: access.loopback,
            allow_unix_sockets: access
                .unix_sockets
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            ..Default::default()
        });
        let permissions =
            PermissionProfile::from_runtime_permissions(&scope, NetworkSandboxPolicy::Restricted);
        // Upstream refuses managed networking under the filesystem-helper profile.
        let manager = if managed {
            SandboxManager::new()
        } else {
            SandboxManager::for_file_system_helpers()
        };
        let command = crate::managed_process::seatbelt_command(
            manager,
            &permissions,
            argv,
            repository,
            network,
        )?;
        if command.first().map(String::as_str) != Some(MACOS_PATH_TO_SEATBELT_EXECUTABLE) {
            return Err("exec_sandbox_unavailable".into());
        }
        sandboxed_seatbelt(
            Path::new(MACOS_PATH_TO_SEATBELT_EXECUTABLE),
            command[1..].to_vec(),
            protected,
            repository,
        )
    }
    #[cfg(windows)]
    if !access.unix_sockets.is_empty() {
        return Err("exec_socket_unavailable".to_owned());
    }
    #[cfg(any(target_os = "linux", windows))]
    {
        let policy = codex_omd_sandbox::Policy {
            loopback: access.loopback,
            unix_sockets: access.unix_sockets.to_vec(),
            ..crate::sandbox::helper_policy(
                &scope(policy, access)?,
                repository,
                protected,
                codex_omd_sandbox::Network::None,
            )?
        };
        let argv = crate::sandbox::helper_argv(&policy, argv)?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).current_dir(repository);
        Ok(command)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (policy, repository, protected, argv, access);
        Err("exec_sandbox_unavailable".to_owned())
    }
}

fn scope(
    policy: &codex_protocol::permissions::FileSystemSandboxPolicy,
    access: &ExecAccess<'_>,
) -> Result<codex_protocol::permissions::FileSystemSandboxPolicy, String> {
    if policy.kind == codex_protocol::permissions::FileSystemSandboxKind::ExternalSandbox {
        return Err("exec_requires_native_sandbox".to_owned());
    }
    if !access.write {
        return crate::sandbox::read_policy(policy, access.scratch);
    }
    let mut scope = policy.clone();
    crate::sandbox::with_scratch(&mut scope, access.scratch)?;
    Ok(scope)
}

#[cfg(target_os = "macos")]
fn sandboxed_seatbelt(
    executable: &Path,
    mut args: Vec<String>,
    protected: &[PathBuf],
    cwd: &Path,
) -> Result<Command, String> {
    if args.first().map(String::as_str) != Some("-p") || args.len() < 2 {
        return Err("exec_sandbox_unavailable".to_owned());
    }
    codex_omd::host::deny_protected(&mut args[1], protected)?;
    let mut command = Command::new(executable);
    command.args(args).current_dir(cwd);
    Ok(command)
}

pub(crate) fn process_request_allowed(
    grants: Option<&codex_omd::ModGrants>,
    request: &codex_omd::ModHostCall,
) -> Result<(), String> {
    if request.operation != "process.start" {
        return Ok(());
    }
    let grants = grants.ok_or("host_caller_inactive")?;
    let fields = request
        .arguments
        .as_object()
        .ok_or("process_arguments_invalid")?;
    if fields.get("network").and_then(Value::as_str) == Some("loopback")
        && !grants
            .capabilities
            .iter()
            .any(|capability| capability == "network")
    {
        return Err("capability_denied: network".into());
    }
    if fields
        .get("environment")
        .and_then(Value::as_object)
        .is_some_and(|environment| {
            environment
                .keys()
                .any(|name| !grants.exec_environment.contains(name))
        })
    {
        return Err("exec_environment_undeclared".into());
    }
    Ok(())
}

pub(crate) const LIFECYCLE_EVENTS: &[&str] = &[
    "intercept",
    "start",
    "resume",
    "idle",
    "stop",
    "turn_start",
    "turn_end",
    "assistant_message",
    "tool_result",
    "workspace_change",
    "compaction_start",
    "compaction_end",
    "agent_end",
    "tool_batch_end",
    "instructions_loaded",
    "thread_settings",
    "worktree",
    "mods_changed",
    "elicitation_result",
];

pub(crate) fn event_allows(event: &str, operation: &str) -> bool {
    LIFECYCLE_EVENTS.contains(&event)
        || event == "workspace_pre_rename"
            && matches!(
                operation,
                "workspace.read"
                    | "process.start"
                    | "process.exchange"
                    | "process.status"
                    | "process.stop"
                    | "process.which"
            )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn call(
    runtime_grants: Option<codex_omd::ModGrants>,
    workspace: &WorkspaceAuthority,
    data_root: &Path,
    environment: Option<&codex_omd::host::Environment>,
    protected: Vec<PathBuf>,
    caller: &str,
    origin: Origin,
    thread: Option<&str>,
    request: codex_omd::ModHostCall,
    active: &dyn Fn() -> bool,
    record_changes: bool,
) -> Result<Value, String> {
    let grants = runtime_grants.ok_or("host_caller_inactive")?;
    let authority = NativeAuthority {
        workspace,
        protected,
    };
    Host {
        authority: &authority,
        data_root,
        environment,
        active,
        record_changes,
    }
    .call(
        &Caller {
            id: caller,
            source_sha256: &grants.source_sha256,
            capabilities: &grants.capabilities,
            exec_environment: &grants.exec_environment,
            os_access: grants.os_access.as_ref(),
            fs_access: grants.fs_access.as_ref(),
            origin,
            thread,
        },
        &request.operation,
        request.arguments,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn process_environment_names_must_be_declared_by_the_manifest() {
        let grants = codex_omd::ModGrants {
            api: codex_omd::MOD_API_VERSION.into(),
            source_sha256: "a".repeat(64),
            capabilities: vec!["exec".into()],
            exec_environment: vec!["RUSTUP_HOME".into()],
            os_access: None,
            approves: None,
            ..Default::default()
        };
        let start = |environment: Value| codex_omd::ModHostCall {
            operation: "process.start".into(),
            arguments: json!({"session":"s","environment":environment}),
        };
        assert!(
            process_request_allowed(Some(&grants), &start(json!({"RUSTUP_HOME":"/r"}))).is_ok()
        );
        assert_eq!(
            process_request_allowed(Some(&grants), &start(json!({"UNDECLARED":"1"}))).unwrap_err(),
            "exec_environment_undeclared"
        );
    }
}
