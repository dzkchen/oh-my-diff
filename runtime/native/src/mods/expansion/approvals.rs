use super::*;
use codex_extension_api::ApprovalGate;
use codex_extension_api::ApprovalGateContributor;
use codex_extension_api::ApprovalGateInput;
use codex_extension_api::ApprovalResultInput;
use codex_omd::ModInvokeOptions;

fn reason(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(512).collect()
}

fn matches(pattern: &str, value: &str) -> bool {
    pattern == "*"
        || pattern == value
        || pattern
            .strip_suffix('*')
            .is_some_and(|prefix| value.starts_with(prefix))
        || pattern
            .strip_prefix("*.")
            .is_some_and(|suffix| value.ends_with(&format!(".{suffix}")))
}

/// A bare pattern matches a program path only where PATH resolves that name, never a same-named file elsewhere.
fn program_matches(pattern: &str, program: &str, repository: &std::path::Path) -> bool {
    let path = std::path::Path::new(program);
    let name = match pattern.contains('*') {
        true => path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| matches(pattern, name)),
        false => Some(pattern),
    };
    matches(pattern, program)
        || path.is_absolute()
            && !pattern.contains(std::path::is_separator)
            && name
                .and_then(|name| codex_omd::host::resolve_program(name, repository))
                .and_then(|resolved| codex_omd::canonical(&resolved).ok())
                .is_some_and(|resolved| {
                    codex_omd::canonical(&path).is_ok_and(|real| real == resolved)
                })
}

/// The one plain command a shell was asked to run, or `None` for anything that could be more than that.
#[cfg(not(windows))]
fn script<'a>(command: &'a Value, repository: &std::path::Path) -> Option<&'a str> {
    let shell = command[0].as_str().is_some_and(|program| {
        ["sh", "bash", "zsh"]
            .iter()
            .any(|shell| program_matches(shell, program, repository))
    });
    match (shell, command[1].as_str(), command[2].as_str()) {
        (true, Some("-c" | "-lc"), Some(script))
            if !script.contains(|c: char| ";&|`$<>(){}\n\\".contains(c)) =>
        {
            Some(script)
        }
        _ => None,
    }
}

/// The one plain command PowerShell was asked to run, or `None` for anything that could be more than that.
#[cfg(windows)]
fn script<'a>(command: &'a Value, repository: &std::path::Path) -> Option<&'a str> {
    let command = command
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    let (program, script) = match command[..] {
        [program, "-Command", script] | [program, "-NoProfile", "-Command", script] => {
            (program, script)
        }
        _ => return None,
    };
    (["powershell", "pwsh"]
        .iter()
        .any(|shell| program_matches(shell, program, repository))
        && script
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || br"._-/\:=+ ".contains(&byte)))
    .then_some(script)
}

/// Resolves symlinks through the deepest existing ancestor; a dangling symlink is unreadable.
fn resolved(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(real) = codex_omd::canonical(&current) {
            return Some(
                missing
                    .into_iter()
                    .rev()
                    .fold(real, |path, part| path.join(part)),
            );
        }
        if current.symlink_metadata().is_ok() {
            return None;
        }
        missing.push(current.file_name()?);
        current = current.parent()?;
    }
}

fn local(value: &Value) -> Option<std::path::PathBuf> {
    serde_json::from_value::<codex_utils_path_uri::PathUri>(value.clone())
        .ok()
        .map(|uri| uri.to_path_buf())
        .or_else(|| value.as_str().map(std::path::PathBuf::from))
}

pub(super) fn within_grant(
    grants: Option<&codex_omd::ModGrants>,
    kind: &str,
    host_decision: &str,
    details: &Value,
    repository: &std::path::Path,
) -> Result<(), String> {
    let grants = grants.ok_or("the mod is not active")?;
    let granted = |name: &str| grants.capabilities.iter().any(|c| c == name);
    let scope = grants
        .approves
        .as_ref()
        .filter(|_| granted("approve"))
        .ok_or("no current approve grant")?;
    if host_decision == "forbidden" && !granted("approve.override") {
        return Err("your rules forbid this and approve.override is not granted".into());
    }
    if !scope.kinds.iter().any(|allowed| allowed == kind) {
        return Err(format!("{kind} requests are outside its grant"));
    }
    let tool = match kind {
        "exec" => {
            let command = &details["command"];
            script(command, repository)
                .map_or_else(
                    || command[0].as_str(),
                    |script| Some(script.split_whitespace().next().unwrap_or_default()),
                )
                .unwrap_or_default()
                .to_owned()
        }
        "mcp_tool" => format!(
            "{}/{}",
            details["server"].as_str().unwrap_or_default(),
            details["tool_name"].as_str().unwrap_or_default()
        ),
        "patch" => "apply_patch".to_owned(),
        "stdin" => "write_stdin".to_owned(),
        _ => "network".to_owned(),
    };
    if !scope.tools.is_empty()
        && !scope
            .tools
            .iter()
            .any(|pattern| program_matches(pattern, &tool, repository))
    {
        return Err(format!("{tool} is outside its grant"));
    }
    let paths: Vec<Value> = match kind {
        "patch" => details["files"].as_array().cloned().unwrap_or_default(),
        "exec" | "stdin" => vec![details["cwd"].clone()],
        _ => Vec::new(),
    };
    if !scope.roots.is_empty() && !scope.roots.iter().any(|root| root == "*") {
        for path in &paths {
            let path = local(path).ok_or("a request path is unreadable")?;
            if path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                return Err(format!("{} is outside its roots", path.display()));
            }
            let real = resolved(&path).ok_or("a request path is unreadable")?;
            if !scope.roots.iter().any(|root| {
                resolved(std::path::Path::new(root)).is_some_and(|root| real.starts_with(root))
            }) {
                return Err(format!("{} is outside its roots", path.display()));
            }
        }
    }
    if kind == "network"
        && !scope.hosts.is_empty()
        && !scope
            .hosts
            .iter()
            .any(|pattern| matches(pattern, details["host"].as_str().unwrap_or_default()))
    {
        return Err("the host is outside its grant".into());
    }
    Ok(())
}

pub(super) fn decide(
    results: Vec<(String, std::io::Result<Value>)>,
    grant: &dyn Fn(&str) -> Result<(), String>,
) -> (ApprovalGate, Option<String>) {
    let mut ask: Option<(String, String)> = None;
    let mut approve: Option<(String, String)> = None;
    for (id, result) in results {
        let value = match result {
            Ok(Value::Null) => continue,
            Ok(value) => value,
            Err(error) => {
                ask.get_or_insert((
                    id.clone(),
                    format!(
                        "Mod {id} approval check failed: {}",
                        reason(&error.to_string())
                    ),
                ));
                continue;
            }
        };
        let single = value.as_object().filter(|object| object.len() == 1);
        match single.and_then(|object| object.iter().next()) {
            Some((key, Value::String(text))) if key == "deny" => {
                return (
                    ApprovalGate::Deny(format!("Mod {id} denied this action: {}", reason(text))),
                    Some(id),
                );
            }
            Some((key, Value::String(text))) if key == "ask" => {
                ask.get_or_insert((
                    id.clone(),
                    format!("Mod {id} requires approval: {}", reason(text)),
                ));
            }
            Some((key, Value::String(text))) if key == "approve" => match grant(&id) {
                Ok(()) => {
                    approve.get_or_insert((
                        id.clone(),
                        format!(
                            "Mod {id} approved this under its delegated grant: {}",
                            reason(text)
                        ),
                    ));
                }
                Err(why) => {
                    ask.get_or_insert((
                        id.clone(),
                        format!("Mod {id} tried to approve, but {}", reason(&why)),
                    ));
                }
            },
            _ => {
                ask.get_or_insert((
                    id.clone(),
                    format!("Mod {id} returned an invalid approval decision"),
                ));
            }
        }
    }
    match (ask, approve) {
        (Some((id, text)), _) => (ApprovalGate::Ask(text), Some(id)),
        (None, Some((id, text))) => (ApprovalGate::Approve(text), Some(id)),
        (None, None) => (ApprovalGate::Continue, None),
    }
}

impl ApprovalGateContributor for Mods {
    fn gate_approval<'a>(
        &'a self,
        input: ApprovalGateInput<'a>,
    ) -> ExtensionFuture<'a, ApprovalGate> {
        Box::pin(async move {
            let selected = clients::for_store(input.turn_store);
            let this = selected.as_deref().unwrap_or(self);
            if !input.assessment {
                record_gate(&this.expansion, input.call_id, None);
            }
            if !this.expansion.approval.load(Ordering::Acquire) {
                return ApprovalGate::Continue;
            }
            let Some(lead) = input.thread_store.get::<Lead>() else {
                return ApprovalGate::Continue;
            };
            let payload = json!({"id": input.call_id, "kind": input.kind,
                "thread_id": lead.thread.to_string(), "turn_id": input.turn_id,
                "agent_id": agent_id(input.thread_store), "host_decision": input.host_decision,
                "policy": input.policy, "details": input.details, "assessment": input.assessment});
            let runtime = this.runtime.clone();
            let cancelled = CancellationToken::new();
            let _cancellation = cancelled.clone().drop_guard();
            let repository = lead.host.repository.clone();
            let (kind, host_decision, details) = (
                input.kind.to_owned(),
                input.host_decision.to_owned(),
                input.details.clone(),
            );
            let results = tokio::task::spawn_blocking(move || {
                let mut runtime = runtime.lock().map_err(|_| "mod_runtime_poisoned")?;
                let results = runtime.event(
                    "approval",
                    payload,
                    ModInvokeOptions {
                        active: &|| !cancelled.is_cancelled(),
                        ..ModInvokeOptions::default()
                    },
                );
                let grants = results
                    .iter()
                    .filter_map(|(id, _)| runtime.grants(id).map(|grants| (id.clone(), grants)))
                    .collect::<BTreeMap<_, _>>();
                Ok::<_, &str>(decide(results, &|id| {
                    within_grant(grants.get(id), &kind, &host_decision, &details, &repository)
                }))
            })
            .await;
            let (gate, owner) = match results {
                Ok(Ok(decided)) => decided,
                _ => (
                    ApprovalGate::Ask("Mod approval checks were unavailable".into()),
                    None,
                ),
            };
            if let Some(owner) = owner.filter(|_| !input.assessment) {
                record_gate(&this.expansion, input.call_id, Some(owner));
            }
            this.cleanup_failed(Some(&lead)).await;
            gate
        })
    }

    fn on_approval_result<'a>(&'a self, input: ApprovalResultInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            let Some(lead) = input.thread_store.get::<Lead>() else {
                return;
            };
            let (core, owner) = clients::cores_for_thread(lead.thread)
                .into_iter()
                .chain(std::iter::once(self.core.clone()))
                .find_map(|core| {
                    let mut gates = core.expansion.gates.lock().ok()?;
                    let index = gates.iter().position(|(call, _)| call == input.call_id)?;
                    let owner = gates.remove(index)?.1;
                    drop(gates);
                    Some((core, owner))
                })
                .unwrap_or_else(|| (self.core.clone(), None));
            if !core.expansion.approval_result.load(Ordering::Acquire) {
                return;
            }
            let mut payload = json!({"id": input.call_id, "kind": input.kind,
                "decision": input.decision, "source": input.source});
            if let Some(owner) = owner.filter(|_| input.source == "mod" || input.source == "user") {
                payload["mod"] = Value::String(owner);
            }
            delivery::push(
                &core.expansion,
                delivery::Pending::Broadcast {
                    event: "approval_result",
                    payload,
                },
            );
        })
    }
}

fn record_gate(expansion: &super::State, call: &str, owner: Option<String>) {
    if let Ok(mut gates) = expansion.gates.lock() {
        gates.retain(|(id, _)| id != call);
        if gates.len() >= 256 {
            gates.pop_front();
        }
        gates.push_back((call.to_owned(), owner));
    }
}
