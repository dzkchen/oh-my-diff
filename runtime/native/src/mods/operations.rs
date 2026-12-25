use super::*;
use crate::workspace_operations::WorkspaceAuthority;
use codex_omd::ModInvokeOptions;
use codex_omd::data_store::Origin;

pub(super) fn data_hosts(
    lead: &Lead,
    authority: WorkspaceAuthority,
) -> codex_omd::scoped_data::ScopedDataHosts {
    codex_omd::scoped_data::ScopedDataHosts::new(
        lead.host.root.clone(),
        authority.repository,
        authority.session_root,
        authority.session_database,
        lead.thread.to_string(),
    )
}

pub(super) async fn data_call(
    lead: &Lead,
    authority: WorkspaceAuthority,
    caller: &Caller<'_>,
    request: ModHostCall,
    cancelled: CancellationToken,
) -> Result<Value, String> {
    let mut hosts = data_hosts(lead, authority);
    let (id, source) = (caller.id.to_owned(), caller.source.to_owned());
    tokio::task::spawn_blocking(move || {
        hosts
            .call(&id, &source, &request.operation, request.arguments, || {
                !cancelled.is_cancelled()
            })
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) struct Caller<'a> {
    pub id: &'a str,
    pub source: &'a str,
    pub grants: Option<ModGrants>,
    pub generation: u64,
    pub origin: Origin,
    pub record_changes: bool,
}

pub(super) fn event_allows(event: &str, operation: &str) -> bool {
    crate::generic_host::event_allows(event, operation)
        || super::expansion::event_allows(event)
        || event == "command"
            && matches!(
                operation,
                "process.status" | "process.exchange" | "settings.write" | "packages.reload"
            )
        || event == "context"
            && (codex_omd::scoped_data::operation(operation)
                || matches!(
                    operation,
                    "store.get"
                        | "store.list"
                        | "routes.list"
                        | "session.info"
                        | "tools.list"
                        | "task.status"
                        | "contract.status"
                        | "workspace.fingerprint"
                ))
        || matches!(event, "component_event" | "component_post" | "command")
            && (codex_omd::host::served(operation)
                || codex_omd::client_surface::SURFACE_OPERATIONS.contains(&operation)
                || matches!(
                    operation,
                    "app.routes"
                        | "model.complete"
                        | "model.fork"
                        | "routes.list"
                        | "routes.status"
                        | "session.info"
                        | "tools.list"
                        | "turns.activity"
                        | "turns.abort"
                        | "events.publish"
                        | "events.schedule"
                        | "events.cancel"
                        | "credentials.list"
                        | "packages.list"
                        | "packages.preview"
                ))
}

pub(super) fn route_info(
    host: &Host,
    route: &config::Route,
    statuses: &super::route_status::Statuses,
) -> Value {
    let available = route.grant.as_ref().is_none_or(|grant| {
        accounting::worker_authorized(
            &grant.path,
            &grant.sha256,
            &host.repository_identity,
            &route.provider,
            &route.model,
            &route.responses_url,
            route.rates.included_subscription,
        )
    });
    json!({"name": route.name, "model": route.model, "provider": route.provider,
        "reasoning": route.reasoning_effort, "roles": route.roles,
        "billing": accounting::billing(Some(&route.rates)),
        "tools": route.tools, "available": available, "credential": route.credential,
        "status": super::route_status::latest(statuses, route)})
}

async fn authority(lead: &Lead, call: Option<&ToolCall<'_>>) -> Result<WorkspaceAuthority, String> {
    match call {
        Some(call) => WorkspaceAuthority::for_call(lead, call).await,
        None => WorkspaceAuthority::for_lead(lead).await,
    }
}

pub(super) fn exclusive(session: &Session) -> Result<OperationGuard, String> {
    acquire_workspace_operation(&session.repository_identity)
}

fn needs_exclusive_workspace(operation: &str, arguments: &Value) -> bool {
    matches!(operation, "workspace.transaction" | "workspace.restore")
        || operation == "exec.run"
            && arguments.get("snapshot").is_none()
            && (arguments.get("write") == Some(&Value::Bool(true))
                || arguments.get("guards").is_some()
                || arguments.get("required_access").is_some())
}

fn workspace_guard(
    operation: &str,
    arguments: &Value,
    repository_identity: &str,
) -> Result<Option<OperationGuard>, String> {
    needs_exclusive_workspace(operation, arguments)
        .then(|| acquire_workspace_operation(repository_identity))
        .transpose()
}

fn notify_contract(core: &Core, lead: &Lead, payload: Value) {
    let runtime = core.runtime.clone();
    let thread = lead.thread.to_string();
    tokio::task::spawn_blocking(move || {
        let _thread = codex_omd::StateThread::enter(Some(thread));
        if let Ok(mut runtime) = runtime.lock() {
            let _ = runtime.event("contract", payload, ModInvokeOptions::default());
        }
    });
}

async fn submit_receipt(
    core: &Core,
    lead: &Lead,
    caller: &Caller<'_>,
    arguments: Value,
) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        kind: String,
        candidate_sha256: String,
        #[serde(default)]
        acceptance_sha256: Option<String>,
        outcome: codex_omd::ReceiptOutcome,
        evidence: codex_omd::resource_data::ResourceRef,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        execution: bool,
        #[serde(default)]
        findings: Vec<codex_omd::ReceiptFinding>,
        #[serde(default)]
        resolves: Vec<String>,
    }
    let input: Input = serde_json::from_value(arguments).map_err(|e| e.to_string())?;
    if input.execution && input.agent.is_some() {
        return Err("receipt_producer_conflict".into());
    }
    let producer = match input.agent {
        Some(handle) => {
            core.agents
                .attest(
                    &handle,
                    caller.id,
                    caller.generation,
                    &lead.session.task,
                    super::agents::AgentClaim {
                        candidate_sha256: &input.candidate_sha256,
                        acceptance_sha256: input.acceptance_sha256.as_deref(),
                        resolves: &input.resolves,
                        evidence: &input.evidence,
                    },
                )
                .await?;
            codex_omd::ReceiptProducer {
                kind: codex_omd::ProducerKind::Agent,
                handle: Some(handle),
            }
        }
        None if input.execution => {
            core.agents.attest_execution(
                lead,
                caller,
                &input.candidate_sha256,
                &input.evidence,
                input.outcome,
            )?;
            codex_omd::ReceiptProducer {
                kind: codex_omd::ProducerKind::Host,
                handle: None,
            }
        }
        None => codex_omd::ReceiptProducer {
            kind: codex_omd::ProducerKind::Lead,
            handle: None,
        },
    };
    let receipt = codex_omd::Receipt {
        kind: input.kind,
        candidate_sha256: input.candidate_sha256,
        acceptance_sha256: input.acceptance_sha256,
        outcome: input.outcome,
        evidence: input.evidence,
        producer,
        findings: input.findings,
        resolves: input.resolves,
        submitted_by: caller.id.to_owned(),
        at: u128::from(codex_omd::peers::now_ms()),
    };
    receipt.validate()?;
    let value = serde_json::to_value(&receipt).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
    let name = format!("receipt-{}.json", codex_omd::sha256_hex(&bytes));
    // Only an accepted receipt leaves evidence; a failed write withdraws it.
    let submitted = {
        let mut contract = lead
            .session
            .contract
            .lock()
            .map_err(|_| "contract_lock_poisoned")?;
        if lead.session.evidence.join(&name).exists() {
            return Err("receipt_duplicate".into());
        }
        let prior = contract.clone();
        let submitted = contract.submit(receipt)?;
        if let Err(error) = lead.session.evidence(&name, &value) {
            *contract = prior;
            return Err(error);
        }
        submitted
    };
    lead.session.persist_contract()?;
    Ok(submitted)
}

pub(super) fn gate(
    core: &Core,
    lead: &Lead,
    gate: codex_omd::Gate,
    candidate_sha256: &str,
    acceptance_sha256: Option<&str>,
) -> Result<contract::GateOutcome, String> {
    let outcome = lead
        .session
        .contract
        .lock()
        .map_err(|_| "contract_lock_poisoned")?
        .gate(gate, candidate_sha256, acceptance_sha256)?;
    notify_contract(core, lead, outcome.event(gate, candidate_sha256));
    Ok(outcome)
}

async fn complete(core: &Core, lead: &Lead, arguments: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        candidate_sha256: String,
        #[serde(default)]
        acceptance_sha256: Option<String>,
    }
    let input: Input = serde_json::from_value(arguments).map_err(|e| e.to_string())?;
    let _workspace_guard = exclusive(&lead.session)?;
    let host = lead.host.clone();
    let current = tokio::task::spawn_blocking(move || contract::current_candidate(&host))
        .await
        .map_err(|e| e.to_string())??;
    if current != input.candidate_sha256 {
        return Err("candidate_changed: the workspace no longer matches candidate_sha256".into());
    }
    let outcome = gate(
        core,
        lead,
        codex_omd::Gate::Complete,
        &current,
        input.acceptance_sha256.as_deref(),
    )?;
    if let Some(refusal) = outcome.refusal() {
        return Ok(refusal);
    }
    let status = lead
        .session
        .contract
        .lock()
        .map_err(|_| "contract_lock_poisoned")?
        .status();
    lead.session.evidence(
        &format!("completion-{current}-{}.json", codex_omd::peers::now_ms()),
        &json!({"candidate_sha256": current, "contract": status}),
    )?;
    Ok(json!({"status": "completed", "receipts": status["receipts"]}))
}

pub(super) async fn dispatch(
    core: &Core,
    lead: &Lead,
    caller: Caller<'_>,
    call: Option<&ToolCall<'_>>,
    request: ModHostCall,
    cancelled: &CancellationToken,
) -> Result<Value, String> {
    dispatch_with_policy(core, lead, caller, call, request, cancelled, None).await
}

pub(super) async fn dispatch_with_policy(
    core: &Core,
    lead: &Lead,
    caller: Caller<'_>,
    call: Option<&ToolCall<'_>>,
    request: ModHostCall,
    cancelled: &CancellationToken,
    policy: Option<&codex_protocol::models::PermissionProfile>,
) -> Result<Value, String> {
    let id = caller.id.to_owned();
    let audited =
        codex_omd::access_receipt(&id, &request, Ok(&Value::Null)).map(|_| request.clone());
    let result = run(core, lead, caller, call, request, cancelled, policy).await;
    if let Some(request) = audited
        && let Some(receipt) =
            codex_omd::access_receipt(&id, &request, result.as_ref().map_err(Clone::clone))
    {
        lead.session.record_access(&receipt);
    }
    result
}

async fn run(
    core: &Core,
    lead: &Lead,
    caller: Caller<'_>,
    call: Option<&ToolCall<'_>>,
    request: ModHostCall,
    cancelled: &CancellationToken,
    policy: Option<&codex_protocol::models::PermissionProfile>,
) -> Result<Value, String> {
    let host = &lead.host;
    let operation = request.operation.clone();
    if operation != "contract.status" {
        lead.restricted(&operation, &request.arguments)?;
    }
    if codex_omd::workspace_refused(&operation, &request.arguments, &host.repository) {
        return Err("workspace_unavailable".into());
    }
    if super::expansion::served(&operation) {
        return super::expansion::dispatch(core, lead, &caller, request, cancelled).await;
    }
    let active = {
        let cancelled = cancelled.clone();
        move || !cancelled.is_cancelled()
    };
    if codex_omd::host::served(&operation) {
        if operation == "exec.run" && request.arguments.get("snapshot").is_some() {
            if request.arguments.get("guards").is_some()
                || request.arguments.get("required_access").is_some()
            {
                return Err("exec_guards_require_live_workspace".into());
            }
            if request.arguments.get("sandbox").is_some() {
                return Err("exec_snapshot_requires_sandbox".into());
            }
            return core
                .agents
                .execute_snapshot(
                    lead,
                    &caller,
                    request.arguments,
                    cancelled,
                    core.environment.clone(),
                    authority(lead, call).await?,
                    policy.cloned(),
                )
                .await;
        }
        let _guard = workspace_guard(
            &operation,
            &request.arguments,
            &lead.session.repository_identity,
        )?;
        let mut authority = authority(lead, call).await?;
        if operation == "exec.run"
            && let Some(policy) = policy
        {
            let permissions = crate::execution::intersect(
                &authority.context.permissions,
                policy,
                &authority.repository,
            )?;
            authority.policy = permissions.file_system_sandbox_policy();
            authority.context.permissions = permissions;
        }
        let (root, protected) = (host.root.clone(), host.protected_paths());
        let (id, thread) = (caller.id.to_owned(), lead.thread.to_string());
        let (grants, origin, record) = (caller.grants, caller.origin, caller.record_changes);
        let environment = core.environment.clone();
        return tokio::task::spawn_blocking(move || {
            crate::generic_host::call(
                grants,
                &authority,
                &root,
                Some(&environment),
                protected,
                &id,
                origin,
                Some(&thread),
                request,
                &active,
                record,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    if operation == "sessions.snapshot" {
        if !caller.grants.as_ref().is_some_and(|grants| {
            grants
                .capabilities
                .iter()
                .any(|cap| cap == "sessions_tools")
        }) {
            return Err("capability_denied: sessions_tools".into());
        }
        let authority = authority(lead, call).await?;
        let scoped = Lead {
            permission_profile: Arc::new(std::sync::Mutex::new(authority.context.permissions)),
            ..lead.clone()
        };
        return core
            .agents
            .history_evidence(&scoped, &caller, request.arguments, cancelled)
            .await;
    }
    if codex_omd::scoped_data::operation(&operation) {
        let authority = authority(lead, call).await?;
        return data_call(lead, authority, &caller, request, cancelled.clone()).await;
    }
    if operation == "workspace.request_rename" {
        if call.is_none() {
            return Err(
                "host_operation_unavailable: workspace.request_rename runs in tools".into(),
            );
        }
        let _guard = exclusive(&lead.session)?;
        let authority = authority(lead, call).await?;
        let runtime = core.input_runtime.clone();
        let lead = lead.clone();
        let generation = caller.generation;
        let protected = host.protected_paths();
        let thread = lead.thread.to_string();
        let environment = core.environment.clone();
        return tokio::task::spawn_blocking(move || {
            let mut runtime = runtime.lock().map_err(|_| "pre_rename_runtime_poisoned")?;
            authority.request_rename(
                request.arguments,
                &mut runtime,
                &lead,
                &protected,
                generation,
                &thread,
                &environment,
                active,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    if operation.starts_with("process.") {
        let environment = if operation == "process.start" {
            let grants = caller.grants.as_ref().ok_or("host_caller_inactive")?;
            core.environment.values(
                Some(&lead.thread.to_string()),
                caller.id,
                caller.source,
                &grants.exec_environment,
            )?
        } else {
            Default::default()
        };
        crate::generic_host::process_request_allowed(caller.grants.as_ref(), &request)?;
        let authority = authority(lead, call).await?;
        let processes = lead.session.processes.clone();
        let (id, source, generation) = (
            caller.id.to_owned(),
            caller.source.to_owned(),
            caller.generation,
        );
        let started = (operation == "process.start").then(|| request.arguments.clone());
        let protected = host.protected_paths();
        let os_access = caller
            .grants
            .as_ref()
            .and_then(|grants| grants.os_access.clone());
        let blit = started
            .as_ref()
            .filter(|arguments| arguments.get("raster").is_some())
            .and_then(|_| super::expansion::blit_sink(core, lead, &caller));
        let thread = lead.thread.to_string();
        let store = host.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            if request.operation == "process.start"
                && request.arguments["sandbox"] == "none"
                && let Some(access) = os_access.as_ref()
            {
                trust_start(
                    access,
                    &request.arguments,
                    &authority.repository,
                    &store,
                    &id,
                    &|path| {
                        authority
                            .policy
                            .can_write_local_path_with_cwd(path, &authority.repository)
                    },
                    &active,
                )?;
            }
            processes.call(
                crate::managed_process::ProcessOwner {
                    thread: Some(&thread),
                    id: &id,
                    source: &source,
                    generation,
                    repository: &authority.repository,
                    policy: &authority.policy,
                    protected: &protected,
                    os_access: os_access.as_ref(),
                    blit: blit.as_ref(),
                    environment: Some(&environment),
                },
                &request.operation,
                request.arguments,
                active,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        if let (Some(arguments), Ok(_)) = (started, &result) {
            super::expansion::process_started(core, lead, caller.id, &arguments);
        }
        return result;
    }
    if operation.starts_with("agents.")
        || matches!(
            operation.as_str(),
            "workspace.integrate"
                | "workspace.snapshot"
                | "workspace.fingerprint"
                | "model.complete"
                | "model.fork"
        )
    {
        let scoped = match (operation.as_str(), call) {
            ("agents.spawn" | "workspace.snapshot" | "workspace.fingerprint", Some(call)) => {
                let authority = WorkspaceAuthority::for_call(lead, call).await?;
                Some(Lead {
                    permission_profile: Arc::new(std::sync::Mutex::new(
                        authority.context.permissions,
                    )),
                    ..lead.clone()
                })
            }
            _ => None,
        };
        let lead = scoped.as_ref().unwrap_or(lead);
        if operation == "workspace.snapshot" {
            return core
                .agents
                .snapshot(lead, &caller, request.arguments, cancelled)
                .await;
        }
        if operation == "workspace.fingerprint" {
            return core
                .agents
                .fingerprint(lead, &caller, request.arguments, cancelled)
                .await;
        }
        let repository = host.repository.clone();
        let before = if operation == "workspace.integrate" && caller.record_changes {
            tokio::task::spawn_blocking(move || codex_omd::change_baseline(&repository))
                .await
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        let result = core
            .agents
            .call(core, lead, &caller, request, cancelled)
            .await;
        if let (Some(before), Ok(_)) = (before, &result) {
            let repository = host.repository.clone();
            let _ = tokio::task::spawn_blocking(move || {
                codex_omd::record_workspace_change(&repository, "transaction", before)
            })
            .await;
        }
        return result;
    }
    if operation.starts_with("http.") || operation.starts_with("mcp.") {
        return super::access::dispatch(core, lead, &caller, request, cancelled).await;
    }
    if operation.starts_with("providers.") || operation.starts_with("sidecars.") {
        return core
            .services
            .call(
                &core.runtime,
                lead,
                caller.id,
                caller.source,
                caller.generation,
                request,
            )
            .await;
    }
    match operation.as_str() {
        "routes.list" => {
            let statuses = host.route_status.snapshot();
            Ok(json!(
                host.route_config()
                    .0
                    .routes_for(caller.id)
                    .into_iter()
                    .map(|route| {
                        let mut info = route_info(host, route, &statuses);
                        if route.provider == caller.id
                            && let Some(data) = &route.data
                        {
                            info["data"] = data.clone();
                        }
                        info
                    })
                    .collect::<Vec<_>>()
            ))
        }
        "routes.status" => {
            host.route_status
                .publish(&host.route_config().0, caller.id, request.arguments)
        }
        "ledger.settle" => {
            let arguments = &request.arguments;
            let (Some(request_id), Some(microusd), Some(source)) = (
                arguments["request_id"].as_str(),
                arguments["microusd"].as_u64(),
                arguments["source"].as_str(),
            ) else {
                return Err("ledger_settle_invalid".into());
            };
            let config = host.route_config().0;
            host.accounts
                .settle_provider(request_id, microusd, source, |provider| {
                    config.billed_rates(provider, Some(caller.id)).is_some()
                })
        }
        "session.info" => {
            let account = host
                .accounts
                .by_thread
                .lock()
                .map_err(|_| "account lock poisoned")?
                .get(&lead.thread.to_string())
                .cloned();
            let config = super::agents::parent_config(lead).await?;
            let snapshot = host
                .manager
                .upgrade()
                .ok_or("native_thread_manager_stopped")?
                .get_thread(lead.thread)
                .await
                .map_err(|e| e.to_string())?
                .config_snapshot()
                .await;
            let turns = core
                .expansion
                .turns
                .lock()
                .map_err(|_| "turn_count_poisoned")?
                .get(&lead.thread.to_string())
                .copied()
                .unwrap_or(0);
            Ok(
                json!({"thread_id": lead.thread.to_string(), "root": codex_omd::slashed(&host.repository),
                "cwd": codex_omd::slashed(snapshot.cwd().as_ref()), "codex_version": env!("CARGO_PKG_VERSION"),
                "omd_version": codex_omd::OMD_HOST_RELEASE, "model": snapshot.model,
                "provider": account.as_ref().map_or(config.model_provider_id.clone(), |account| account.provider.clone()),
                "route": account.and_then(|account| account.route), "turns_started": turns,
                "process_id": crate::accounting::process_id()}),
            )
        }
        "task.status" => {
            host.refresh_session(&lead.session)?;
            let config = host.route_config().0;
            Ok(json!({"ledger": lead.ledger(), "limits": config.limits,
            "worker_limits": config.worker_limits}))
        }
        "peers.list" | "peers.send" => {
            let endpoints = super::peering::current_endpoints(core).await;
            core.peering.call(lead, &caller, request, endpoints)
        }
        "power.hold" | "power.release" => {
            if operation == "power.hold" && caller.origin != Origin::Event {
                return Err("host_operation_event_only: power.hold".into());
            }
            let power = lead.session.power.clone();
            let (id, source) = (caller.id.to_owned(), caller.source.to_owned());
            tokio::task::spawn_blocking(move || {
                if request.operation == "power.hold" {
                    power.hold(&id, &source, &request.arguments)
                } else {
                    power.release(&id, &request.arguments)
                }
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "turns.abort" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                turn_id: String,
            }
            if !matches!(caller.origin, Origin::UserCommand | Origin::Event) {
                return Err("host_operation_user_or_event_only: turns.abort".into());
            }
            let input: Input = serde_json::from_value(request.arguments)
                .map_err(|_| "turn_abort_arguments_invalid")?;
            if input.turn_id.is_empty() || input.turn_id.len() > 128 {
                return Err("turn_abort_arguments_invalid".into());
            }
            let manager = lead
                .host
                .manager
                .upgrade()
                .ok_or("native_thread_manager_stopped")?;
            let thread = manager
                .get_thread(lead.thread)
                .await
                .map_err(|error| error.to_string())?;
            if cancelled.is_cancelled() {
                return Err("callback_cancelled".into());
            }
            let accepted = tokio::select! {
                biased;
                result = thread.interrupt_if_no_pending_input(&input.turn_id) => {
                    result.map_err(|error| error.to_string())?
                }
                () = cancelled.cancelled() => {
                    return Err("callback_cancelled".into());
                }
            };
            Ok(json!({"accepted": accepted}))
        }
        "turns.queue" | "turns.queued" | "turns.dequeue" => {
            let core = core.this.upgrade().ok_or("native_host_stopped")?;
            core.autonomy.call(&core, lead, &caller, request)
        }
        "receipts.submit" => submit_receipt(core, lead, &caller, request.arguments).await,
        "task.complete" => complete(core, lead, request.arguments).await,
        "contract.status" => Ok(lead
            .session
            .contract
            .lock()
            .map_err(|_| "contract_lock_poisoned")?
            .status()),
        "contract.restrict" => {
            let restricted = lead
                .session
                .contract
                .lock()
                .map_err(|_| "contract_lock_poisoned")?
                .restrict(request.arguments)?;
            lead.session.persist_contract()?;
            Ok(restricted)
        }
        _ => Err(format!("unsupported_host_operation: {operation}")),
    }
}

fn trust_start(
    access: &codex_omd::ModOsAccess,
    arguments: &Value,
    repository: &std::path::Path,
    store: &std::path::Path,
    id: &str,
    writable: &dyn Fn(&std::path::Path) -> bool,
    active: &dyn Fn() -> bool,
) -> Result<(), String> {
    let (Some(name), Some(path), Some(sha256)) = (
        arguments["name"].as_str(),
        arguments["path"].as_str(),
        arguments["sha256"].as_str(),
    ) else {
        return Err("process_program_or_arguments_invalid".to_owned());
    };
    let path = std::path::Path::new(path);
    if codex_omd::host::unrestricted_program(access, name, repository)? != path {
        return Err("process_program_or_arguments_invalid".to_owned());
    }
    if codex_omd::host::program_hash(path).ok().as_deref() != Some(sha256) {
        return Err("process_executable_changed".to_owned());
    }
    if !codex_omd::program_trust::ensure(store, id, path, sha256, repository, writable, active)? {
        return Err("process_program_declined".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_can_only_exchange_with_or_check_existing_processes() {
        for operation in ["process.status", "process.exchange"] {
            assert!(event_allows("command", operation), "{operation}");
            assert!(!event_allows("component_event", operation), "{operation}");
            assert!(!event_allows("component_post", operation), "{operation}");
        }
        for operation in ["process.start", "process.which", "process.stop"] {
            assert!(!event_allows("command", operation), "{operation}");
        }
    }

    #[test]
    fn terminal_configuration_mutations_are_admitted_only_during_commands() {
        for operation in ["settings.write", "packages.reload"] {
            assert!(event_allows("command", operation));
            for event in [
                "component_event",
                "component_post",
                "context",
                "tool",
                "terminal",
            ] {
                assert!(!event_allows(event, operation), "{event}: {operation}");
            }
        }
    }

    #[test]
    fn unsandboxed_process_start_checks_the_program_before_asking() {
        use crate::test_programs::PROGRAM;
        let access = codex_omd::ModOsAccess {
            programs: vec![PROGRAM.into()],
            network: true,
        };
        let (repository, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let sh = codex_omd::host::unrestricted_program(&access, PROGRAM, repository.path()).unwrap();
        let start = |path: &std::path::Path| {
            trust_start(
                &access,
                &json!({"name": PROGRAM, "path": path, "sha256": "aa"}),
                repository.path(),
                store.path(),
                "m",
                &|_| true,
                &|| true,
            )
        };
        assert_eq!(
            start(&std::env::current_exe().unwrap()),
            Err("process_program_or_arguments_invalid".into())
        );
        assert_eq!(start(&sh), Err("process_executable_changed".into()));
        assert_eq!(
            codex_omd::program_trust::pinned(store.path(), "m", &sh),
            None
        );
    }

    #[test]
    fn live_exec_write_reserves_the_workspace_across_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let repository = temp.path().to_str().unwrap();
        let write = json!({"program":"sh","write":true});
        assert!(
            workspace_guard("exec.run", &json!({"program":"sh"}), repository)
                .unwrap()
                .is_none()
        );
        assert!(
            workspace_guard(
                "exec.run",
                &json!({"program":"sh","write":true,"snapshot":{"sha256":"x"}}),
                repository
            )
            .unwrap()
            .is_none()
        );
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let write = &write;
            scope.spawn(move || {
                let _guard = workspace_guard("exec.run", write, repository)
                    .unwrap()
                    .unwrap();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
            held_rx.recv().unwrap();
            assert!(
                workspace_guard("workspace.restore", &json!({}), repository)
                    .err()
                    .unwrap()
                    .contains("workspace_operation_active")
            );
            release_tx.send(()).unwrap();
        });
        let _guard = workspace_guard("exec.run", &write, repository)
            .unwrap()
            .unwrap();
    }
}
