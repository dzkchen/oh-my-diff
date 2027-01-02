mod activity;
mod approvals;
mod delivery;
mod tool_batch;
mod tool_output;
mod tool_specs;

use super::*;
use codex_omd::app_routes::InvocationContext;
use codex_omd::data_store::Origin;
use operations::Caller;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;

pub(super) use activity::BATCH_LIMIT;
pub(super) use activity::command_ended;
pub(super) use activity::files;
pub(super) use activity::over_batch_limit;
pub(super) use activity::resume_payload;
pub(super) use activity::tool_finished;
pub(super) use activity::tool_started;
pub(super) use activity::turn_ended;
pub(super) use activity::turn_started;
pub(super) use delivery::lead_started;
pub(super) use delivery::process_started;
pub(super) use delivery::release_owner;
pub(super) use delivery::release_thread;
pub(super) use delivery::retain_sources;
pub(super) use tool_batch::tool_before_payload;

pub(super) fn broadcast(state: &State, event: &'static str, payload: Value) {
    delivery::push(state, delivery::Pending::Broadcast { event, payload });
}

pub(super) fn broadcast_thread(
    state: &State,
    thread: ThreadId,
    event: &'static str,
    payload: Value,
) {
    delivery::push(
        state,
        delivery::Pending::ThreadBroadcast {
            thread,
            event,
            payload,
        },
    );
}

pub(super) fn worktree(state: &State, phase: &str, path: &std::path::Path, owner: &str) {
    broadcast(
        state,
        "worktree",
        json!({"phase": phase, "path": codex_omd::slashed(path).display().to_string(), "owner": owner}),
    );
}

const CORE_OPERATIONS: &[&str] = &[
    "app.routes",
    "workspace.watch",
    "workspace.unwatch",
    "events.publish",
    "credentials.list",
    "routes.select",
    "models.context_window",
    "turns.activity",
    "packages.list",
    "packages.index",
    "packages.preview",
    "packages.reload",
    "plugins.components",
    "settings.write",
    "tools.list",
    "tools.define",
    "tools.undefine",
    "tools.invoke",
    "tools.check",
    "tools.original",
    "events.schedule",
    "events.cancel",
];

type Timers = BTreeMap<(String, String, String), (String, u64, tokio::task::JoinHandle<()>)>;

#[derive(Default)]
pub(super) struct State {
    active: Mutex<Option<Vec<String>>>,
    recording: AtomicBool,
    tool_output: AtomicBool,
    approval: AtomicBool,
    approval_result: AtomicBool,
    tool_specs: AtomicBool,
    tool_inventory: AtomicBool,
    tool_specs_required: AtomicBool,
    inventories: Mutex<std::collections::HashMap<ThreadId, Value>>,
    tool_batch: AtomicBool,
    gates: Mutex<std::collections::VecDeque<(String, Option<String>)>>,
    current: Mutex<Option<CurrentLead>>,
    leads: Mutex<std::collections::HashMap<ThreadId, LeadHandle>>,
    threads: Mutex<std::collections::HashMap<ThreadId, LeadHandle>>,
    commands: Mutex<std::collections::HashSet<String>>,
    running: Mutex<BTreeMap<String, String>>,
    starting: AtomicU64,
    pub(super) turns: Mutex<BTreeMap<String, u64>>,
    restarted: Mutex<BTreeMap<String, bool>>,
    watches: Mutex<Option<Arc<crate::workspace_watch::WorkspaceWatches>>>,
    bus_scope: BusScope,
    subscribed: Mutex<BTreeSet<String>>,
    bus_cursor: Mutex<String>,
    subscriptions: Mutex<Vec<(String, codex_omd::ModSubscriptions)>>,
    wake: Arc<tokio::sync::Notify>,
    /// Wakes the task that repeats timers, so a slow repeat holds up no other mod.
    repeat: Arc<tokio::sync::Notify>,
    delivery: Mutex<Option<Delivery>>,
    pending: Mutex<std::collections::VecDeque<delivery::Pending>>,
    dropped: AtomicU64,
    timers: Mutex<Timers>,
    timer_sequence: AtomicU64,
    /// Timers in delivery that can still be delivered again: their callback only read, and wasn't cancelled.
    timer_claims: Mutex<BTreeSet<(String, String, String)>>,
    timer_deliveries: Mutex<std::collections::HashMap<(ThreadId, String), std::time::Instant>>,
    core: std::sync::OnceLock<std::sync::Weak<Core>>,
    pub(super) invokers: Mutex<BTreeMap<String, Arc<codex_extension_api::ToolInvokerSlot>>>,
    pub(super) invoked: Mutex<BTreeMap<String, String>>,
    pub(super) originals: Mutex<BTreeMap<(String, String), Arc<str>>>,
    pub(super) invocations: AtomicU64,
    pub(super) definitions: Mutex<Vec<codex_omd::ModAgentDefinition>>,
    pub(super) agent_offers: Mutex<Option<bool>>,
    pub(super) agent_spawn: Mutex<Option<bool>>,
    pub(super) turn_stop: Mutex<Option<bool>>,
    pub(super) peers: AtomicBool,
}

pub(super) struct TurnStart<'a>(&'a AtomicU64);

impl Drop for TurnStart<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct BusScope(Option<String>);

impl Drop for BusScope {
    fn drop(&mut self) {
        if let Some(scope) = &self.0
            && let Ok(mut bus) = codex_omd::event_bus::global().lock()
        {
            bus.release_scope(scope);
        }
    }
}

struct Delivery {
    task: tokio::task::JoinHandle<()>,
    repeats: tokio::task::JoinHandle<()>,
    _wake: codex_omd::client_surface::Registration,
    _activity: codex_omd::turn_activity::ReaderRegistration,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.task.abort();
        self.repeats.abort();
    }
}

#[derive(Clone)]
pub(super) struct LeadHandle {
    host: Arc<Host>,
    session: std::sync::Weak<Session>,
    thread: ThreadId,
    owner: String,
    depth: u32,
    permission_profile: Arc<Mutex<PermissionProfile>>,
}

struct CurrentLead {
    lead: LeadHandle,
    displayed: bool,
}

impl LeadHandle {
    fn new(lead: &Lead) -> Self {
        Self {
            host: lead.host.clone(),
            session: Arc::downgrade(&lead.session),
            thread: lead.thread,
            owner: lead.owner.clone(),
            depth: lead.depth,
            permission_profile: lead.permission_profile.clone(),
        }
    }

    fn upgrade(&self) -> Option<Lead> {
        Some(Lead {
            host: self.host.clone(),
            session: self.session.upgrade()?,
            thread: self.thread,
            owner: self.owner.clone(),
            depth: self.depth,
            permission_profile: self.permission_profile.clone(),
        })
    }
}

impl State {
    pub(super) fn scoped(bus_scope: Option<String>, core: std::sync::Weak<Core>) -> Self {
        Self {
            core: core.into(),
            bus_scope: BusScope(bus_scope),
            ..Self::default()
        }
    }

    pub(super) fn current(&self) -> Option<Lead> {
        self.current
            .lock()
            .ok()?
            .as_ref()
            .and_then(|current| current.lead.upgrade())
    }

    pub(super) fn focus<R>(
        &self,
        lead: &Lead,
        displayed: bool,
        update: impl FnOnce(bool) -> R,
    ) -> Option<R> {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = current
            .as_ref()
            .filter(|previous| previous.lead.session.strong_count() > 0);
        let changed = previous.is_none_or(|previous| previous.lead.thread != lead.thread);
        let pinned = previous.is_some_and(|previous| previous.displayed);
        if pinned && changed && !displayed {
            return None;
        }
        if previous.is_none_or(|previous| {
            previous.lead.thread != lead.thread
                || !std::ptr::eq(previous.lead.session.as_ptr(), Arc::as_ptr(&lead.session))
        }) && let Some(core) = self.core.get().and_then(std::sync::Weak::upgrade)
        {
            core.views.bind_render_context(
                core.terminal_owner.as_deref(),
                Some(&lead.thread.to_string()),
            );
        }
        *current = Some(CurrentLead {
            lead: LeadHandle::new(lead),
            displayed: pinned || displayed,
        });
        Some(update(changed))
    }

    pub(super) fn turn_start(&self) -> TurnStart<'_> {
        self.starting.fetch_add(1, Ordering::SeqCst);
        TurnStart(&self.starting)
    }

    pub(super) fn turn_starting(&self) -> bool {
        self.starting.load(Ordering::SeqCst) > 0
    }

    pub(super) fn turn_running(&self, thread: ThreadId) -> bool {
        self.running
            .lock()
            .is_ok_and(|running| running.contains_key(&thread.to_string()))
    }

    pub(super) fn lead(&self, thread: ThreadId) -> Option<Lead> {
        self.leads.lock().ok()?.get(&thread)?.upgrade()
    }

    pub(super) fn thread(&self, thread: ThreadId) -> Option<Lead> {
        self.threads.lock().ok()?.get(&thread)?.upgrade()
    }

    fn delivery_thread(&self, thread: ThreadId) -> Option<Lead> {
        self.thread(thread).or_else(|| {
            let current = self.current.lock().ok()?;
            let current = current.as_ref()?;
            (current.displayed && current.lead.thread == thread)
                .then(|| current.lead.upgrade())
                .flatten()
        })
    }

    pub(super) fn prepare_thread(&self, core: &Arc<Core>, lead: &Lead) {
        let _ = self.core.set(Arc::downgrade(core));
        if let Ok(runtime) = core.runtime.try_lock() {
            self.refresh(&runtime);
        }
        delivery::ensure_delivery(core);
        self.leads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(lead.thread, LeadHandle::new(lead));
    }

    pub(super) fn thread_started(&self, lead: &Lead) {
        if let Ok(mut threads) = self.threads.lock() {
            threads.retain(|_, handle| handle.session.strong_count() > 0);
            threads.insert(lead.thread, LeadHandle::new(lead));
        }
    }

    fn refresh(&self, runtime: &ModHost) -> bool {
        self.tool_output
            .store(runtime.has_event("tool_output"), Ordering::Release);
        self.approval
            .store(runtime.has_event("approval"), Ordering::Release);
        let tool_specs = runtime.intercepts("tool_specs");
        self.tool_inventory.store(
            tool_specs.is_some()
                || runtime.intercepts("tool").is_some()
                || runtime.owners().iter().any(|(id, _)| {
                    runtime.grants(id).is_some_and(|grants| {
                        grants.capabilities.iter().any(|cap| cap == "inventory")
                    })
                }),
            Ordering::Release,
        );
        if !self.tool_inventory.load(Ordering::Acquire)
            && let Ok(mut inventories) = self.inventories.lock()
        {
            inventories.clear();
        }
        self.tool_specs
            .store(tool_specs.is_some(), Ordering::Release);
        self.tool_specs_required
            .store(tool_specs == Some(true), Ordering::Release);
        self.tool_batch.store(
            runtime.replacement_owner("tool_batch").is_some(),
            Ordering::Release,
        );
        self.approval_result
            .store(runtime.has_event("approval_result"), Ordering::Release);
        if let Ok(mut subscriptions) = self.subscriptions.lock() {
            *subscriptions = runtime.subscriptions();
        }
        if !delivery::sync_bus(self).is_empty() {
            self.wake.notify_one();
        }
        if let Ok(mut definitions) = self.definitions.lock() {
            *definitions = runtime.agent_definitions();
        }
        if let Ok(mut offers) = self.agent_offers.lock() {
            *offers = runtime.intercepts("agent_offers");
        }
        if let Ok(mut spawn) = self.agent_spawn.lock() {
            *spawn = runtime.intercepts("agent_spawn");
        }
        if let Ok(mut stop) = self.turn_stop.lock() {
            *stop = runtime.intercepts("turn_stop");
        }
        self.peers.store(
            !super::peering::endpoints(runtime).is_empty(),
            Ordering::Release,
        );
        let mut active: Vec<String> = runtime.owners().into_iter().map(|(id, _)| id).collect();
        active.sort();
        if let Ok(mut previous) = self.active.lock()
            && previous
                .replace(active.clone())
                .is_none_or(|previous| previous != active)
        {
            broadcast(
                self,
                "mods_changed",
                serde_json::json!({ "active": active }),
            );
        }
        let recording = runtime.uses_operation("turns.activity");
        self.recording.swap(recording, Ordering::AcqRel) && !recording
    }

    pub(super) fn tool_output_active(&self) -> bool {
        self.tool_output.load(Ordering::Acquire)
    }
}

pub(super) fn served(operation: &str) -> bool {
    CORE_OPERATIONS.contains(&operation)
        || codex_omd::client_surface::SURFACE_OPERATIONS.contains(&operation)
}

pub(super) fn event_allows(event: &str) -> bool {
    matches!(
        event,
        "process_event"
            | "channel"
            | "approval_result"
            | "timer"
            | "tool_output"
            | "model_response"
            | "turn_queue"
            | "peer_message"
            | "peer_receipt"
    )
}

type HostFn<'a> = &'a mut dyn FnMut(&str, ModHostCall) -> std::io::Result<Value>;

pub(super) async fn run<T: Send + 'static>(
    core: &Core,
    lead: &Lead,
    event: &'static str,
    origin: Origin,
    job: impl FnOnce(&Mutex<ModHost>, HostFn<'_>, &dyn Fn() -> bool) -> T + Send + 'static,
) -> Option<T> {
    let runtime = core.runtime.clone();
    let cancelled = CancellationToken::new();
    let _cancellation = cancelled.clone().drop_guard();
    let (requests, mut receiver) = tokio::sync::mpsc::channel::<HostRequest>(1);
    let generation = Arc::new(AtomicU64::new(0));
    let (flag, current) = (cancelled.clone(), generation.clone());
    let thread = lead.thread.to_string();
    let handle = tokio::task::spawn_blocking(move || {
        let _thread = codex_omd::StateThread::enter(Some(thread));
        let facts = {
            let runtime = runtime.lock().ok()?;
            current.store(runtime.generation(), Ordering::Release);
            facts(&runtime)
        };
        let active = || !flag.is_cancelled();
        let mut host = |id: &str, request: ModHostCall| {
            if !operations::event_allows(event, &request.operation) {
                return Err(std::io::Error::other(format!(
                    "host_operation_unavailable: {} is not available during {event}",
                    request.operation
                )));
            }
            forward(&requests, &facts, id, request, &active)
        };
        Some(job(&runtime, &mut host, &active))
    });
    while let Some(call) = receiver.recv().await {
        let dispatched = operations::dispatch(
            core,
            lead,
            Caller {
                id: &call.caller,
                source: &call.source,
                grants: call.grants,
                generation: generation.load(Ordering::Acquire),
                origin,
                record_changes: true,
            },
            None,
            call.request,
            &cancelled,
        );
        let value = SERIALIZED.scope(event != "tool_output", dispatched).await;
        let _ = call.reply.send(value.map_err(std::io::Error::other));
    }
    let result = handle.await.ok().flatten();
    core.cleanup_failed(Some(lead)).await;
    core.publish_workspace_changes(lead).await;
    result
}

pub(super) async fn invoke_one(
    core: &Core,
    lead: &Lead,
    id: String,
    event: &'static str,
    payload: Value,
) -> Option<Result<Value, String>> {
    invoke_one_guarded(core, lead, id, event, payload, None).await
}

async fn invoke_one_guarded(
    core: &Core,
    lead: &Lead,
    id: String,
    event: &'static str,
    payload: Value,
    timer: Option<(String, String, u64, bool)>,
) -> Option<Result<Value, String>> {
    let (views, owner, ledger) = (core.views.clone(), core.host.clone(), lead.ledger());
    let terminal_owner = core.terminal_owner.clone();
    let timer_core = core.this.upgrade()?;
    let timer_thread = lead.thread.to_string();
    run(
        core,
        lead,
        event,
        Origin::Event,
        move |runtime, host, active| {
            let (generation, before) = {
                let runtime = runtime.lock().map_err(|_| "mod_runtime_poisoned")?;
                if matches!(event, "peer_message" | "peer_receipt") {
                    let access = runtime
                        .grants(&id)
                        .and_then(|grants| grants.peer_access)
                        .ok_or("grant_expired: peers")?;
                    if event == "peer_message"
                        && access.projects != "any"
                        && payload["from"]["repository"].as_str()
                            != codex_omd::slashed(&owner.repository).to_str()
                    {
                        return Err("peer_scope_denied".to_owned());
                    }
                }
                if let Some((key, source, incarnation, _)) = &timer {
                    // Validate source and schedule identity at the generation capture boundary.
                    let mut timers = timer_core
                        .expansion
                        .timers
                        .lock()
                        .map_err(|_| "timer_state_poisoned")?;
                    let slot = (timer_thread.clone(), id.clone(), key.clone());
                    if timers
                        .get(&slot)
                        .is_none_or(|(_, current, _)| current != incarnation)
                    {
                        return Ok(Value::Null);
                    }
                    timers.remove(&slot);
                    if !runtime
                        .owners()
                        .iter()
                        .any(|(owner, active)| owner == &id && active.sha256 == *source)
                    {
                        return Ok(Value::Null);
                    }
                    timer_core
                        .expansion
                        .timer_claims
                        .lock()
                        .map_err(|_| "timer_state_poisoned")?
                        .insert(slot);
                }
                if !runtime.registered(&id, event) {
                    return Ok(Value::Null);
                }
                (runtime.generation(), runtime.state(&id).cloned())
            };
            let retries = std::cell::Cell::new(matches!(&timer, Some((.., true))));
            let result = codex_omd::invoke_shared(
                runtime,
                &id,
                generation,
                event,
                "",
                payload,
                codex_omd::ModInvokeOptions {
                    active,
                    host: codex_omd::ModHostCallback::Scoped(host),
                    retries: Some(&retries),
                    ..codex_omd::ModInvokeOptions::default()
                },
            )
            .map_err(|error| error.to_string());
            if !retries.get()
                && let Some((key, ..)) = timer
                && let Ok(mut claims) = timer_core.expansion.timer_claims.lock()
            {
                claims.remove(&(timer_thread, id.clone(), key));
            }
            // The tool_result event that follows every tool_output republishes the view.
            if event != "tool_output"
                && let Ok(mut runtime) = runtime.lock()
                && runtime.state(&id) != before.as_ref()
            {
                publish(
                    &mut runtime,
                    &owner,
                    &views,
                    terminal_owner.as_deref(),
                    event,
                    ledger,
                    active,
                );
            }
            result
        },
    )
    .await
}

tokio::task_local! {
    /// Set while serving a callback outside any tool call, whose `tools.invoke` waits for the turn's tool gate.
    static SERIALIZED: bool;
    /// Set while running work an attached client caused; its surface calls carry `remote`.
    pub(crate) static REMOTE: bool;
    /// Set while serving host calls of a tool call's interceptor chain, to that call id.
    pub(super) static CHAIN_CALL: String;
}

pub(super) fn bounded_output(mut output: String) -> (String, bool) {
    if output.len() <= codex_omd::TOOL_OUTPUT_BYTES {
        return (output, false);
    }
    output.truncate(output.floor_char_boundary(codex_omd::TOOL_OUTPUT_BYTES));
    (output, true)
}

async fn tool_call(
    core: &Core,
    lead: &Lead,
    caller: &Caller<'_>,
    request: ModHostCall,
) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        tool: String,
        arguments: Value,
    }
    let input: Input = serde_json::from_value(request.arguments).map_err(|e| e.to_string())?;
    if input.tool.is_empty()
        || input.tool.len() > 128
        || !(input.arguments.is_object() || input.arguments.is_string())
        || input.arguments.to_string().len() > 64 * 1024
    {
        return Err("tool_arguments_invalid".into());
    }
    let invoker = core
        .expansion
        .invokers
        .lock()
        .map_err(|_| "tool_invokers_poisoned")?
        .get(&lead.thread.to_string())
        .and_then(|slot| slot.get())
        .ok_or("tools_unavailable: this thread has not started a turn")?;
    if request.operation == "tools.check" {
        let check = invoker.check(&input.tool, input.arguments).await?;
        return Ok(
            json!({"decision": check.decision, "reason": check.reason, "authority": check.authority}),
        );
    }
    let sequence = core.expansion.invocations.fetch_add(1, Ordering::AcqRel);
    let call_id = format!("mod-{}-{sequence}", caller.id);
    core.expansion
        .invoked
        .lock()
        .map_err(|_| "tool_invocations_poisoned")?
        .insert(call_id.clone(), caller.id.to_owned());
    let outcome = invoker
        .invoke(codex_extension_api::ToolInvocationRequest {
            call_id: call_id.clone(),
            tool: input.tool,
            arguments: input.arguments,
            serialized: SERIALIZED
                .try_with(|serialized| *serialized)
                .unwrap_or(false),
        })
        .await;
    if let Ok(mut invoked) = core.expansion.invoked.lock() {
        invoked.remove(&call_id);
    }
    let outcome = outcome?;
    let (output, truncated) = bounded_output(outcome.output);
    Ok(
        json!({"call_id": call_id, "output": output, "success": outcome.success, "truncated": truncated}),
    )
}

pub(super) async fn dispatch(
    core: &Core,
    lead: &Lead,
    caller: &Caller<'_>,
    request: ModHostCall,
    cancelled: &CancellationToken,
) -> Result<Value, String> {
    let host = lead.host.clone();
    let blocking = |job: Box<dyn FnOnce() -> Result<Value, String> + Send>| async move {
        tokio::task::spawn_blocking(job)
            .await
            .map_err(|error| error.to_string())?
    };
    match request.operation.as_str() {
        "app.routes" => Ok(codex_omd::app_routes::routes()),
        "workspace.watch" => delivery::watch(core, lead, caller, request.arguments),
        "workspace.unwatch" => delivery::unwatch(core, caller.id, &request.arguments),
        "events.publish" => delivery::publish(core, lead, caller.id, request.arguments),
        "events.schedule" => delivery::schedule(core, lead, caller, request.arguments),
        "events.cancel" => delivery::cancel(core, lead, caller.id, &request.arguments),
        "turns.activity" => activity::read(core, lead, request.arguments).await,
        "routes.select" if request.arguments["scope"] != "new_threads" => {
            select_route(lead, caller.id, request.arguments)
        }
        "models.context_window" => {
            let arguments = request.arguments;
            blocking(Box::new(move || {
                crate::model_windows::call(&host.root, arguments)
            }))
            .await
        }
        "tools.list" => tool_specs::list(core, lead),
        "tools.invoke" | "tools.check" => tool_call(core, lead, caller, request).await,
        "tools.original" => tool_output::stored(core, lead, caller, request.arguments).await,
        "tools.define" | "tools.undefine" => {
            let mut runtime = core.runtime.lock().map_err(|_| "mod_runtime_poisoned")?;
            if request.operation == "tools.define" {
                runtime.define_tool(caller.id, caller.generation, request.arguments)
            } else {
                runtime.undefine_tool(caller.id, &request.arguments)
            }
            .map_err(|error| error.to_string())
        }
        "credentials.list" => {
            let caller = caller.id.to_owned();
            blocking(Box::new(move || {
                codex_omd::credentials::CredentialProfiles::open(&host.root)
                    .and_then(|profiles| profiles.visible(&caller))
                    .map(Value::Array)
                    .map_err(|error| error.to_string())
            }))
            .await
        }
        "packages.list" => {
            let store =
                codex_omd::ModStore::open(core.host.root.clone()).map_err(|e| e.to_string())?;
            let runtime = core
                .input_runtime
                .lock()
                .map_err(|_| "mod_runtime_poisoned")?;
            let status = runtime.status();
            let listed = if request.arguments["fields"]
                .as_array()
                .is_none_or(|fields| fields.iter().any(|field| field == "settings_schema"))
            {
                codex_omd::package_controls::list_fields(
                    &store,
                    Some(&status),
                    Value::Null,
                    Some(&core.host.repository),
                    core.terminal_owner.as_deref(),
                )
            } else {
                codex_omd::package_controls::list(&store, Some(&status))
            }
            .map_err(|e| e.to_string())?;
            let listed = runtime
                .configuration_listing(listed)
                .map_err(|e| e.to_string())?;
            codex_omd::package_controls::project_fields(listed, request.arguments)
                .map_err(|e| e.to_string())
        }
        "packages.preview" => core
            .input_runtime
            .lock()
            .map_err(|_| "mod_runtime_poisoned")?
            .preview_configuration(request.arguments)
            .map(|preview| preview.public)
            .map_err(|e| e.to_string()),
        "packages.index" => {
            let arguments = request.arguments;
            blocking(Box::new(move || {
                codex_omd::ModStore::open(host.root.clone())
                    .and_then(|store| codex_omd::package_controls::index(&store, arguments))
                    .map_err(|error| error.to_string())
            }))
            .await
        }
        "packages.reload" if matches!(caller.origin, Origin::UserCommand) => {
            codex_omd::ModStore::open(core.host.root.clone())
                .and_then(|store| codex_omd::package_controls::reload(&store))
                .map_err(|e| e.to_string())
        }
        "plugins.components" if matches!(caller.origin, Origin::UserCommand) => {
            blocking(Box::new(move || {
                let home = codex_omd::host::codex_home().ok_or("codex_home_unavailable")?;
                codex_omd::ModStore::open(host.root.clone())
                    .and_then(|store| codex_omd::plugin_component::components(&store, &home))
                    .map_err(|error| error.to_string())
            }))
            .await
        }
        "packages.reload" | "plugins.components" => {
            Err(format!("host_operation_user_only: {}", request.operation))
        }
        "settings.write" if matches!(caller.origin, Origin::UserCommand) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Write {
                id: Option<String>,
                scope: Option<String>,
                values: Value,
                target: Option<String>,
                #[serde(default)]
                reset: Vec<String>,
            }
            let arguments: Write =
                serde_json::from_value(request.arguments).map_err(|e| e.to_string())?;
            let id = arguments.id.unwrap_or_else(|| caller.id.to_owned());
            let caller = caller.id.to_owned();
            let thread = lead.thread.to_string();
            let cancelled = cancelled.clone();
            Box::pin(run(
                core,
                lead,
                "intercept",
                Origin::Event,
                move |runtime, host, active| {
                    codex_omd::write_settings_shared(
                        runtime,
                        &id,
                        &arguments.values,
                        arguments.target.as_deref().unwrap_or("shared"),
                        &arguments.reset,
                        arguments.scope.as_deref(),
                        &caller,
                        Some(&thread),
                        &|| active() && !cancelled.is_cancelled(),
                        host,
                    )
                    .map_err(|error| error.to_string())
                },
            ))
            .await
            .ok_or("mod_runtime_poisoned")?
        }
        "settings.write" => Err("host_operation_user_only: settings.write".into()),
        _ => surface(core, lead, caller, request, cancelled).await,
    }
}

fn select_route(lead: &Lead, caller: &str, arguments: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        route: String,
        scope: String,
    }
    let input: Input = serde_json::from_value(arguments).map_err(|error| error.to_string())?;
    let persistent = match input.scope.as_str() {
        "next_request" => false,
        "thread" => true,
        _ => return Err("route_scope_invalid".into()),
    };
    let (routing, reload_error) = lead.host.route_config();
    let route = routing
        .route(&input.route, config::RouteRole::Lead, Some(caller))
        .ok_or_else(|| match &reload_error {
            Some(error) => format!("route_not_configured: {}; {error}", input.route),
            None => format!("route_not_configured: {}", input.route),
        })?;
    let mut accounts = lead
        .host
        .accounts
        .by_thread
        .lock()
        .map_err(|_| "account lock poisoned")?;
    let account = accounts
        .get_mut(&lead.thread.to_string())
        .filter(|account| account.owner == "lead" && account.route.is_some())
        .ok_or_else(|| format!("route_unavailable_for_thread: {}", input.route))?;
    if account.route.as_deref() != Some(route.name.as_str()) {
        if route.provider != account.provider {
            return Err(format!("route_unavailable_for_thread: {}", input.route));
        }
        lead.session
            .task
            .authorize_route(&route.provider, &route.model)
            .map_err(|error| error.to_string())?;
        account
            .lead_routes
            .retain(|candidate| candidate.name != route.name);
        account.lead_routes.push(crate::request_route(route));
    }
    drop(accounts);
    SELECTIONS
        .lock()
        .map_err(|_| "route_selection_poisoned")?
        .insert(lead.thread.to_string(), (route.name.clone(), persistent));
    let statuses = lead.host.route_status.snapshot();
    Ok(
        json!({"route": operations::route_info(&lead.host, route, &statuses), "effective_at": "next_request"}),
    )
}

static SELECTIONS: Mutex<BTreeMap<String, (String, bool)>> = Mutex::new(BTreeMap::new());

pub(crate) fn take_route_selection(thread: &str) -> Option<String> {
    let mut selections = SELECTIONS.lock().ok()?;
    let (route, persistent) = selections.get(thread)?.clone();
    if !persistent {
        selections.remove(thread);
    }
    Some(route)
}

pub(in crate::mods) fn blit_sink(
    core: &Core,
    lead: &Lead,
    caller: &Caller<'_>,
) -> Option<crate::managed_process::BlitSink> {
    let grants = caller.grants.as_ref()?;
    if !grants
        .capabilities
        .iter()
        .any(|capability| capability == "terminal")
    {
        return None;
    }
    let remote = REMOTE.try_with(|remote| *remote).unwrap_or(false);
    let (id, source, generation, thread) = (
        caller.id.to_owned(),
        caller.source.to_owned(),
        caller.generation,
        lead.thread.to_string(),
    );
    let runtime = core.runtime.clone();
    let owner = id.clone();
    let admitted_source = source.clone();
    let capabilities = grants.capabilities.clone();
    let verified = Arc::new(Mutex::new(None::<std::time::Instant>));
    let last = verified.clone();
    let current = move || {
        let age = last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|at| at.elapsed());
        if age.is_some_and(|age| age < std::time::Duration::from_millis(250)) {
            return Ok(());
        }
        let mut runtime = match runtime.try_lock() {
            Ok(runtime) => runtime,
            Err(std::sync::TryLockError::WouldBlock)
                if age.is_some_and(|age| age < std::time::Duration::from_secs(2)) =>
            {
                return Ok(());
            }
            Err(std::sync::TryLockError::WouldBlock) => runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        let result = runtime
            .refresh(&|| true)
            .map_err(|_| codex_omd::client_surface::BlitError::retryable("callback_cancelled"))
            .and_then(|_| {
                runtime
                    .grants(&owner)
                    .is_some_and(|grants| {
                        grants.source_sha256 == admitted_source
                            && grants.capabilities == capabilities
                    })
                    .then_some(())
                    .ok_or_else(|| {
                        codex_omd::client_surface::BlitError::new(
                            codex_omd::client_surface::BlitErrorKind::Revoked,
                            "process_raster_revoked",
                        )
                    })
            });
        *last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            result.is_ok().then(std::time::Instant::now);
        result
    };
    let terminal_owner = core.terminal_owner.clone();
    Some(Arc::new(move |arguments, active| {
        let _terminal_owner =
            codex_omd::client_surface::enter_terminal_owner(terminal_owner.clone());
        current()?;
        let verified = verified.clone();
        let active: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            active()
                && verified
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(2))
        });
        codex_omd::client_surface::with_admission(&source, generation, None, || {
            codex_omd::client_surface::call_classified(
                &id,
                "terminal.blit",
                arguments,
                InvocationContext::Event,
                remote,
                Some(&thread),
                None,
                active,
            )
        })
    }))
}

async fn surface(
    core: &Core,
    lead: &Lead,
    caller: &Caller<'_>,
    request: ModHostCall,
    cancelled: &CancellationToken,
) -> Result<Value, String> {
    let context = match caller.origin {
        Origin::UserCommand | Origin::Cli => InvocationContext::User,
        Origin::Tool | Origin::Event => InvocationContext::Event,
    };
    let remote = REMOTE.try_with(|remote| *remote).unwrap_or(false);
    let thread = lead.thread.to_string();
    let capabilities = caller
        .grants
        .as_ref()
        .map(|grants| grants.capabilities.clone())
        .ok_or("host_caller_inactive")?;
    let (id, operation) = (caller.id.to_owned(), request.operation);
    let routes = if operation == "app.request" {
        lead.host
            .route_config()
            .0
            .routes
            .iter()
            .filter(|route| route.roles.contains(&config::RouteRole::Lead))
            .map(|route| (route.model.clone(), route.provider.clone()))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let repository = lead.host.repository.clone();
    let arguments = request.arguments;
    let cancelled = cancelled.clone();
    let surface_authority = caller
        .grants
        .as_ref()
        .map(|grants| grants.surface_authority.clone());
    let runtime = core.input_runtime.clone();
    let generation = caller.generation;
    let source = caller.source.to_owned();
    let terminal_user =
        matches!(caller.origin, Origin::UserCommand) && core.terminal_owner.is_some();
    let terminal_owner = core.terminal_owner.clone();
    let admitted_source = source.clone();
    let admission_cancelled = Arc::new(AtomicBool::new(false));
    let relay = tokio_util::task::AbortOnDropHandle::new(tokio::spawn({
        let (token, flag) = (cancelled.clone(), admission_cancelled.clone());
        async move {
            token.cancelled().await;
            flag.store(true, Ordering::Release);
        }
    }));
    tokio::task::spawn_blocking(move || {
        let _relay = relay;
        let _terminal_owner = codex_omd::client_surface::enter_terminal_owner(terminal_owner);
        let _terminal_user = codex_omd::client_surface::enter_terminal_user(terminal_user);
        let _authority = surface_authority.map(codex_omd::client_surface::Authority::enter);
        let owner = id.clone();
        let admitted_capabilities = capabilities.clone();
        let active: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            if cancelled.is_cancelled() {
                return false;
            }
            let mut runtime = runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if runtime.refresh(&|| true).is_err() {
                return false;
            }
            runtime.grants(&owner).is_some_and(|grants| {
                grants.source_sha256 == source && grants.capabilities == admitted_capabilities
            })
        });
        codex_omd::client_surface::with_admission(
            &admitted_source,
            generation,
            Some(admission_cancelled),
            || {
                if operation == "app.request" {
                    return codex_omd::client_surface::app_request(
                        &id,
                        &capabilities,
                        context,
                        remote,
                        Some(&thread),
                        &repository,
                        &routes,
                        arguments,
                        active,
                    );
                }
                codex_omd::client_surface::call(
                    &id,
                    &operation,
                    arguments,
                    context,
                    remote,
                    Some(&thread),
                    None,
                    active,
                )
            },
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
#[path = "expansion_tests.rs"]
mod tests;
